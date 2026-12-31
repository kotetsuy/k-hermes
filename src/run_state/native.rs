use super::*;
use crate::{host, provenance::Build};
use std::process::Child;

pub struct Native {
    queue: Queue,
    worker: Option<Child>,
    build: Option<Build>,
}

pub(super) fn settings(p: &Profile) -> Value {
    json!({"profile":p.profile,"conditions":p.conditions,"metric":p.metric,"minimum":p.minimum})
}

impl Native {
    pub fn open(base: &Path, min: f64) -> io::Result<Self> {
        let (profile, metric) = if cfg!(target_os = "macos") {
            ("metal-copy", "copy_GB_s")
        } else {
            ("hip-benchmark", "fill_GB_s")
        };
        let profile = Profile {
            profile: profile.into(),
            metric: metric.into(),
            minimum: Some(min),
            maximum: None,
            conditions: json!({"bytes":16777216,"iterations":32,"warmup":1,"unit":"GB/s",
                "correctness":"full readback","verification":"commit+sha256-v1"}),
            mock_values: [0.; LIMIT],
            delay_ms: 0,
        };
        Ok(Self {
            queue: Queue::open(base, profile, "native", "native-runs")?,
            worker: None,
            build: Build::current().ok(),
        })
    }

    pub fn capabilities(&self, workspace: Option<&str>) -> Value {
        json!({"profile":settings(&self.queue.profile),"stats":self.queue.stats(workspace),
            "max_attempts":LIMIT,"approval":"manual","build":self.build,"commit_verification_required":true})
    }

    pub fn has_request(&self, id: &str) -> bool {
        self.queue
            .runs
            .values()
            .any(|r| r.history.iter().any(|t| t.request.request_id == id))
    }

    pub fn call(&mut self, req: &Value, workspace: Option<&str>, limit: u64) -> io::Result<Value> {
        let args = &req["arguments"];
        if req["name"] == "host_benchmark" {
            let Ok(request) = serde_json::from_value::<Request>(args.clone()) else {
                return Ok(json!({"error":"invalid benchmark fields"}));
            };
            if request.timeout_sec > limit || !cfg!(any(target_os = "linux", target_os = "macos")) {
                return Ok(json!({"error":"benchmark exceeds Host limits or is unsupported"}));
            }
            // Replays must remain readable across a Host upgrade, even when the old
            // request refers to a different binary. submit_in never requeues them.
            if !self.has_request(&request.request_id) {
                let Some(build) = &self.build else {
                    return Ok(json!({"error":"unverified_build"}));
                };
                if request.commit != build.commit {
                    return Ok(json!({"error":"commit_mismatch","host_commit":build.commit}));
                }
            }
            return self.queue.submit_in(request, workspace);
        }
        let task = self
            .queue
            .runs
            .values()
            .filter(|r| r.contract["workspace"] == json!(workspace))
            .flat_map(|r| &r.history)
            .find(|t| t.task_id == args["task_id"]);
        let Some(task) = task else {
            return Ok(json!({"error":"unknown task"}));
        };
        if req["name"] == "host_cancel" && task.state == Running {
            host::stop(&mut self.worker).map_err(io::Error::other)?;
        }
        self.queue.call(req.clone())
    }

    // Compare enqueue times only while both queues are idle. Never preempt approval or execution.
    pub fn precedes(&self, other: Option<Instant>) -> bool {
        self.queue.pending.front().is_some_and(|(id, since)| {
            self.queue.runs[id].last().state != Queued || other.is_none_or(|time| *since <= time)
        })
    }

    pub fn tick(&mut self, line: Option<&str>) -> io::Result<()> {
        self.tick_with(line, |profile, build| {
            // macOS launches by pathname, which may have been replaced while
            // waiting for the operator. Check before spawning as well as in the child.
            if Build::current().as_ref().ok() != Some(build) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "binary_mismatch",
                ));
            }
            host::fixed_command(profile, Some(build)).and_then(host::spawn)
        })
    }

    fn tick_with(
        &mut self,
        line: Option<&str>,
        launch: impl FnOnce(&str, &Build) -> io::Result<Child>,
    ) -> io::Result<()> {
        let q = &mut self.queue;
        if self.worker.is_none() {
            // tick persists the approved Running state before we start the fixed worker.
            q.advance(line, self.build.as_ref())?;
            let Some((id, _)) = q.pending.front() else {
                return Ok(());
            };
            let run = q.runs.get_mut(id).unwrap();
            if run.last().state != Running {
                return Ok(());
            }
            let task = run.last();
            let Some(build) = self
                .build
                .as_ref()
                .filter(|b| b.commit == task.request.commit && task.approval["build"] == json!(b))
            else {
                run.current().stop(Failed, "approval_build_mismatch");
                run.persist(&q.root)?;
                q.pending.pop_front();
                return Ok(());
            };
            match launch(&q.profile.profile, build) {
                Ok(child) => self.worker = Some(child),
                Err(e) => {
                    let reason = if e.kind() == io::ErrorKind::InvalidData {
                        "binary_mismatch"
                    } else {
                        "worker_spawn"
                    };
                    run.current().stop(Failed, reason);
                    run.persist(&q.root)?;
                    q.pending.pop_front();
                }
            }
            return Ok(());
        }
        let id = &q.pending.front().unwrap().0;
        let run = q.runs.get_mut(id).unwrap();
        let task = run.current();
        if q.since.elapsed() >= Duration::from_secs(task.request.timeout_sec) {
            host::stop(&mut self.worker).map_err(io::Error::other)?;
            task.stop(TimedOut, "attempt_timeout");
        } else if let Some(status) = self.worker.as_mut().unwrap().try_wait()? {
            let output = host::fixed_output(self.worker.as_mut().unwrap());
            self.worker = None;
            finish(task, &q.root, &q.profile, status.code(), output)?;
        } else {
            return Ok(());
        }
        run.persist(&q.root)?;
        q.pending.pop_front();
        Ok(())
    }
}

fn finish(
    task: &mut Attempt,
    root: &Path,
    p: &Profile,
    code: Option<i32>,
    output: Value,
) -> io::Result<()> {
    task.exit_code = code;
    let bytes = if p.profile == "metal-copy" {
        "bytes_per_copy"
    } else {
        "bytes_per_fill"
    };
    if code.is_none() {
        task.stop(Interrupted, "worker_interrupted");
    } else if matches!(
        output["error"].as_str(),
        Some("unverified_build" | "binary_mismatch")
    ) {
        task.stop(Failed, "binary_mismatch");
    } else if code != Some(0) || output.get("error").is_some() {
        task.stop(Failed, "execution");
    } else if output["build"] != task.approval["build"]
        || output["build"]["commit"] != task.request.commit
    {
        task.stop(Failed, "worker_build_mismatch");
    } else if output["verified"] != true
        || output[bytes] != p.conditions["bytes"]
        || output["iterations"] != p.conditions["iterations"]
        || !output[&p.metric]
            .as_f64()
            .is_some_and(|n| n.is_finite() && n > 0.)
    {
        task.stop(Failed, "invalid_worker_result");
    } else {
        // Keep the binary identity per attempt, so a retry can use a new commit.
        let mut checked = p.clone();
        checked.conditions["build"] = output["build"].clone();
        checked.conditions["commit_verified"] = json!(true);
        task.record(root, &checked, output[&p.metric].clone(), true)?;
        task.validation["commit_verified"] = json!(task.validation["check"] == p.metric);
    }
    Ok(())
}

impl Drop for Native {
    fn drop(&mut self) {
        let _ = host::stop(&mut self.worker);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn request(n: u32) -> Value {
        json!({"name":"host_benchmark","arguments":{"version":1,"run_id":"trial","request_id":format!("req-{n}"),
            "commit":format!("{n:040x}"),"profile":if cfg!(target_os="macos"){"metal-copy"}else{"hip-benchmark"},"timeout_sec":10}})
    }

    fn test_build(n: u32) -> Build {
        Build {
            commit: format!("{n:040x}"),
            sha256: format!("{n:064x}"),
        }
    }

    // Exercise the real worker output path without GPU access or a configurable command in production.
    fn fixture(native: &mut Native, n: u32, speed: f64, verified: bool) -> Value {
        worker_fixture(native, n, speed, verified, test_build(n))
    }
    fn worker_fixture(
        native: &mut Native,
        n: u32,
        speed: f64,
        verified: bool,
        reported: Build,
    ) -> Value {
        native.build = Some(test_build(n));
        let task = native.call(&request(n), None, 10).unwrap();
        let id = task["task_id"].as_str().unwrap();
        native.tick(None).unwrap();
        let metric = &native.queue.profile.metric;
        let data = json!({"build":reported,"verified":verified,"bytes_per_copy":16777216,"bytes_per_fill":16777216,"iterations":32,(metric):speed});
        let path = native.queue.root.join("trial/state.json");
        native
            .tick_with(Some(&format!("approve {id}")), |profile, _| {
                assert_eq!(profile, task["profile"]);
                let state: Value = serde_json::from_str(&ipc::load(&path)?)?;
                assert_eq!(state["history"][n as usize - 1]["state"], "running");
                Command::new("/bin/echo")
                    .arg(data.to_string())
                    .stdout(Stdio::piped())
                    .spawn()
            })
            .unwrap();
        while native.worker.is_some() {
            native.tick(None).unwrap();
            thread::sleep(Duration::from_millis(2));
        }
        native.call(&request(n), None, 10).unwrap()
    }

    #[test]
    fn native_retry_recovery_and_threshold() {
        let base = std::env::temp_dir().join(ipc::nonce().unwrap());
        mkdir(&base).unwrap();
        let mut native = Native::open(&base, 10.).unwrap();
        assert!(native.call(&request(1), None, 9).unwrap()["error"].is_string());
        let first = fixture(&mut native, 1, 9.9, true);
        assert_eq!(first["run_state"], "retryable");
        assert_eq!(first["backend"], "native");
        assert_eq!(first["commit_verified"], true);
        assert!(base.join(first["artifact"].as_str().unwrap()).is_file());
        drop(native);
        let mut changed = Native::open(&base, 9.).unwrap();
        changed.build = Some(test_build(2));
        assert!(changed.call(&request(2), None, 10).unwrap()["error"].is_string());
        drop(changed);
        let mut native = Native::open(&base, 10.).unwrap();
        assert_eq!(native.call(&request(1), None, 10).unwrap(), first);
        let second = fixture(&mut native, 2, 10., true);
        assert_eq!(second["run_state"], "accepted");
        assert_eq!(second["history"].as_array().unwrap().len(), 2);
        assert_eq!(native.capabilities(None)["stats"]["final_pass_rate"], 1.);
        assert!(native.call(&request(3), None, 10).unwrap()["error"].is_string());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn native_exhaustion_and_early_stop() {
        for count in [1, 3] {
            let base = std::env::temp_dir().join(ipc::nonce().unwrap());
            mkdir(&base).unwrap();
            let mut native = Native::open(&base, 10.).unwrap();
            let mut last = Value::Null;
            for n in 1..=count {
                last = fixture(&mut native, n, 9., true);
            }
            if count == 1 {
                let stop = json!({"name":"host_exhaust","arguments":{"task_id":last["task_id"]}});
                assert!(native.call(&stop, Some("/other"), 10).unwrap()["error"].is_string());
                last = native.call(&stop, None, 10).unwrap();
            }
            assert_eq!(last["run_state"], "exhausted");
            native.build = Some(test_build(count + 1));
            assert!(native.call(&request(count + 1), None, 10).unwrap()["error"].is_string());
            fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn native_cancel_and_timeout_reap_worker() {
        for cancel in [true, false] {
            let base = std::env::temp_dir().join(ipc::nonce().unwrap());
            mkdir(&base).unwrap();
            let mut native = Native::open(&base, 0.).unwrap();
            native.build = Some(test_build(1));
            let task = native.call(&request(1), None, 10).unwrap();
            let id = task["task_id"].as_str().unwrap();
            native.tick(None).unwrap();
            native
                .tick_with(Some(&format!("approve {id}")), |_, _| {
                    Command::new("sleep").arg("30").spawn()
                })
                .unwrap();
            if cancel {
                native
                    .call(
                        &json!({"name":"host_cancel","arguments":{"task_id":id}}),
                        None,
                        10,
                    )
                    .unwrap();
            } else {
                native.queue.since -= Duration::from_secs(11);
                native.tick(None).unwrap();
            }
            assert!(native.worker.is_none());
            assert!(native.queue.pending.is_empty());
            assert_eq!(
                native.call(&request(1), None, 10).unwrap()["state"],
                if cancel { "cancelled" } else { "timed_out" }
            );
            fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn changed_approval_and_worker_identity_block_execution() {
        let base = std::env::temp_dir().join(ipc::nonce().unwrap());
        mkdir(&base).unwrap();
        let mut native = Native::open(&base, 0.).unwrap();
        native.build = None;
        assert_eq!(
            native.call(&request(1), None, 10).unwrap()["error"],
            "unverified_build"
        );
        native.build = Some(test_build(2));
        assert_eq!(
            native.call(&request(1), None, 10).unwrap()["error"],
            "commit_mismatch"
        );
        assert!(native.queue.pending.is_empty());
        native.build = Some(test_build(1));
        let task = native.call(&request(1), None, 10).unwrap();
        native.tick(None).unwrap();
        native.build.as_mut().unwrap().sha256 = "0".repeat(64);
        let id = task["task_id"].as_str().unwrap();
        native
            .tick_with(Some(&format!("approve {id}")), |_, _| {
                panic!("launched mismatched worker")
            })
            .unwrap();
        let stopped = native.call(&request(1), None, 10).unwrap();
        assert_eq!(stopped["result"]["check"], "approval_build_mismatch");
        assert_eq!(stopped["commit_verified"], false);
        fs::remove_dir_all(base).unwrap();

        let base = std::env::temp_dir().join(ipc::nonce().unwrap());
        mkdir(&base).unwrap();
        let mut native = Native::open(&base, 0.).unwrap();
        let mut reported = test_build(1);
        reported.sha256 = "0".repeat(64);
        let result = worker_fixture(&mut native, 1, 100., true, reported);
        assert_eq!(result["run_state"], "blocked");
        assert_eq!(result["result"]["check"], "worker_build_mismatch");
        assert!(result["artifact"].is_null());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn invalid_readback_blocks_retry() {
        let base = std::env::temp_dir().join(ipc::nonce().unwrap());
        mkdir(&base).unwrap();
        let mut native = Native::open(&base, 0.).unwrap();
        let result = fixture(&mut native, 1, 100., false);
        assert_eq!(result["run_state"], "blocked");
        assert_eq!(result["result"]["check"], "invalid_worker_result");
        assert!(result["artifact"].is_null());
        fs::remove_dir_all(base).unwrap();
    }
}
