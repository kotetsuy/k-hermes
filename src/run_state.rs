// Shared durable state machine. Only Native owns a worker process.
mod native;
use crate::{
    contract::{Profile, Request, FILE, LIMIT},
    ipc, validator,
};
pub use native::Native;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn save(dir: &Path, file: &str, value: &impl Serialize) -> io::Result<()> {
    let tmp = dir.join(ipc::nonce()?);
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(&serde_json::to_vec(value)?)?;
    f.sync_all()?;
    fs::rename(tmp, dir.join(file))?;
    fs::File::open(dir)?.sync_all()
}
fn mkdir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    fs::File::open(path.parent().unwrap())?.sync_all()
}
#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy, Debug)]
#[serde(rename_all = "snake_case")]
enum State {
    Queued,
    AwaitingApproval,
    Running,
    Succeeded,
    TimedOut,
    Cancelled,
    Interrupted,
    Failed,
}
use State::*;
#[derive(Serialize, Deserialize)]
struct Attempt {
    request: Request,
    task_id: String,
    state: State,
    created_ms: u64,
    approval: Value,
    artifact: Option<String>,
    exit_code: Option<i32>,
    validation: Value,
    elapsed_ms: u64,
}
impl Attempt {
    fn record(&mut self, root: &Path, p: &Profile, value: Value, correct: bool) -> io::Result<()> {
        let id = &self.request.run_id;
        let dir = root.join(id).join(&self.task_id);
        mkdir(&dir)?;
        let data = json!({"task_id":self.task_id,"commit":self.request.commit,"profile":p.profile,
            "conditions":p.conditions,"correct":correct,"metrics":{(p.metric.clone()):value}});
        save(&dir, FILE, &data)?;
        self.artifact = Some(format!(
            "{}/{id}/{}/{FILE}",
            root.file_name().unwrap().to_string_lossy(),
            self.task_id
        ));
        self.exit_code = Some(0);
        self.state = Succeeded;
        self.elapsed_ms = now().saturating_sub(self.created_ms);
        self.validation =
            validator::check(&dir.join(FILE), &self.request, &self.task_id, p, true, 0);
        Ok(())
    }
    fn active(&self) -> bool {
        matches!(self.state, Queued | AwaitingApproval | Running)
    }
    fn stop(&mut self, state: State, reason: &str) {
        self.state = state;
        self.elapsed_ms = now().saturating_sub(self.created_ms);
        self.validation = json!({"passed":false,"retryable":false,"check":reason,
            "resume":"Review evidence and permissions before submitting a new run."});
    }
}

#[derive(Serialize, Deserialize)]
struct Run {
    contract: Value,
    history: Vec<Attempt>,
    no_fix: bool,
}
impl Run {
    fn last(&self) -> &Attempt {
        self.history.last().unwrap()
    }
    fn current(&mut self) -> &mut Attempt {
        self.history.last_mut().unwrap()
    }
    fn state(&self) -> &'static str {
        let t = self.last();
        if t.active() {
            "pending"
        } else if t.state == Cancelled {
            "cancelled"
        } else if t.validation["passed"] == true {
            "accepted"
        } else if t.validation["retryable"] != true {
            "blocked"
        } else if self.no_fix || self.history.len() >= LIMIT {
            "exhausted"
        } else {
            "retryable"
        }
    }
    fn view(&self, index: usize) -> Value {
        let t = &self.history[index];
        let mut view = json!({"task_id":t.task_id,"request_id":t.request.request_id,"commit":t.request.commit,
            "state":t.state,"run_id":t.request.run_id,"run_state":self.state(),
            "latest_task_id":self.last().task_id,"latest_commit":self.last().request.commit,
            "history":self.history,
            "result":t.validation,"backend":self.contract["backend"],"artifact":t.artifact,"exit_code":t.exit_code,
            "no_fix":self.no_fix});
        if self.contract["backend"] == "native" {
            view["commit_verified"] = json!(t.validation["commit_verified"] == true);
            view["build"] = t.approval["build"].clone();
            view["profile"] = json!(t.request.profile);
            view["benchmark"] = self.contract["profile"].clone();
            view["approval"] = json!("manual");
        }
        view
    }
    fn persist(&self, root: &Path) -> io::Result<()> {
        save(&root.join(&self.last().request.run_id), "state.json", self)
    }
}

fn contract(p: &Profile, req: &Request) -> Value {
    json!({"backend":"mock","profile":p,"validator_version":1,"max_attempts":LIMIT,
        "timeout_sec_per_attempt":req.timeout_sec,"required_artifact":FILE,"run_id":req.run_id})
}
struct Queue {
    root: PathBuf,
    profile: Profile,
    runs: BTreeMap<String, Run>,
    pending: VecDeque<(String, Instant)>,
    backend: &'static str,
    since: Instant,
}
impl Queue {
    fn load(base: &Path, profile: Profile) -> io::Result<Self> {
        Self::open(base, profile, "mock", "runs")
    }
    fn open(
        base: &Path,
        profile: Profile,
        backend: &'static str,
        folder: &str,
    ) -> io::Result<Self> {
        let root = base.join(folder);
        let mut queue = Self {
            root: root.clone(),
            backend,
            profile,
            runs: BTreeMap::new(),
            pending: VecDeque::new(),
            since: Instant::now(),
        };
        if !root.try_exists()? {
            return Ok(queue);
        }
        ipc::check(&root)?;
        let mut ids = std::collections::BTreeSet::new();
        for entry in fs::read_dir(&root)? {
            let path = entry?.path();
            ipc::check(&path)?;
            let mut run: Run = serde_json::from_str(&ipc::load(&path.join("state.json"))?)?;
            if run.contract["backend"] != backend
                || run.history.is_empty()
                || run.history.len() > LIMIT
                || run.history.iter().any(|t| {
                    !t.request.valid()
                        || root.join(&t.request.run_id) != path
                        || !ids.insert(t.request.request_id.clone())
                })
            {
                return Err(io::Error::other("invalid run history"));
            }
            if run.history[..run.history.len() - 1]
                .iter()
                .any(Attempt::active)
            {
                return Err(io::Error::other("inconsistent active attempts"));
            }
            if run.last().active() {
                run.current().stop(Interrupted, "host_restart");
                run.persist(&root)?;
            }
            queue.runs.insert(run.last().request.run_id.clone(), run);
        }
        Ok(queue)
    }
    fn submit(&mut self, req: Request) -> io::Result<Value> {
        self.submit_in(req, None)
    }
    fn submit_in(&mut self, req: Request, workspace: Option<&str>) -> io::Result<Value> {
        if !req.valid() {
            return Ok(json!({"error":"invalid benchmark request"}));
        }
        for run in self.runs.values() {
            if let Some(i) = run
                .history
                .iter()
                .position(|t| t.request.request_id == req.request_id)
            {
                return Ok(
                    if run.history[i].request == req
                        && run.contract["workspace"] == json!(workspace)
                    {
                        run.view(i)
                    } else {
                        json!({"error":"request_id conflict"})
                    },
                );
            }
        }
        if req.profile != self.profile.profile {
            return Ok(json!({"error":"profile unavailable"}));
        }
        let id = req.run_id.clone();
        let mut spec = contract(&self.profile, &req);
        if self.backend == "native" {
            spec["backend"] = json!(self.backend);
            spec["workspace"] = json!(workspace);
            spec["profile"] = native::settings(&self.profile);
        }
        if let Some(run) = self.runs.get(&id) {
            if run.state() != "retryable"
                || run.contract != spec
                || run.history.iter().any(|t| t.request.commit == req.commit)
            {
                return Ok(
                    json!({"error":"requires retryable run, unchanged contract and new commit"}),
                );
            }
        } else {
            if self.runs.len() >= 1024 {
                return Ok(json!({"error":"run limit reached"}));
            }
            self.runs.insert(
                id.clone(),
                Run {
                    contract: spec,
                    history: vec![],
                    no_fix: false,
                },
            );
        }
        let run = self.runs.get_mut(&id).unwrap();
        run.history.push(Attempt {
            request: req,
            task_id: ipc::nonce()?,
            created_ms: now(),
            state: Queued,
            validation: Value::Null,
            artifact: None,
            approval: Value::Null,
            exit_code: None,
            elapsed_ms: 0,
        });
        // Publish only once the initial queued state is durable.
        if run.history.len() == 1 {
            if !self.root.try_exists()? {
                mkdir(&self.root)?;
            }
            ipc::check(&self.root)?;
            let staging = self
                .root
                .parent()
                .unwrap()
                .join(format!(".new-{}", ipc::nonce()?));
            mkdir(&staging)?;
            save(&staging, "state.json", run)?;
            fs::rename(staging, self.root.join(&id))?;
            fs::File::open(&self.root)?.sync_all()?;
        } else {
            run.persist(&self.root)?;
        }
        self.pending.push_back((id, Instant::now()));
        Ok(run.view(run.history.len() - 1))
    }
    fn stats(&self, workspace: Option<&str>) -> Value {
        let mut counts = BTreeMap::new();
        let mut stops = BTreeMap::new();
        let (mut first, mut passed, mut total, mut attempts, mut elapsed) = (0, 0, 0, 0, 0u64);
        for r in self.runs.values().filter(|r| {
            r.contract["profile"]["profile"] == self.profile.profile
                && r.contract["workspace"] == json!(workspace)
        }) {
            *counts.entry(r.state()).or_insert(0) += 1;
            attempts += r.history.len();
            elapsed += r.history.iter().map(|t| t.elapsed_ms).sum::<u64>();
            if matches!(r.state(), "pending" | "retryable") {
                continue;
            }
            total += 1;
            if r.state() != "accepted" {
                let reason = if r.no_fix {
                    "no_fix"
                } else {
                    r.last().validation["check"].as_str().unwrap_or("unknown")
                };
                *stops.entry(reason).or_insert(0) += 1;
            }
            if r.state() == "accepted" {
                passed += 1;
                if r.history.len() == 1 {
                    first += 1
                }
            }
        }
        let rate = |n: i32| (total > 0).then(|| n as f64 / total as f64);
        json!({"states":counts,"stop_reasons":stops,"attempts":attempts,"elapsed_ms":elapsed,
            "first_pass_rate":rate(first),"final_pass_rate":rate(passed)})
    }
    fn call(&mut self, req: Value) -> io::Result<Value> {
        let args = &req["arguments"];
        let name = req["name"].as_str().unwrap_or("");
        match name {
            "host_capabilities" if args == &json!({}) || args.is_null() => {
                return Ok(json!({
                "backend":"mock","max_running":1,"profile":self.profile,"stats":self.stats(None)}))
            }
            "host_benchmark" => {
                return match serde_json::from_value(args.clone()) {
                    Ok(r) => self.submit(r),
                    Err(_) => Ok(json!({"error":"invalid benchmark fields"})),
                }
            }
            "host_status" | "host_result" | "host_cancel" | "host_exhaust"
                if args.as_object().is_some_and(|m| m.len() == 1) => {}
            _ => return Ok(json!({"error":"unknown tool or invalid arguments"})),
        }
        for (id, r) in &mut self.runs {
            let Some(i) = r.history.iter().position(|t| t.task_id == args["task_id"]) else {
                continue;
            };
            if name == "host_cancel" && r.history[i].active() {
                r.history[i].stop(Cancelled, "user_cancelled");
                self.pending.retain(|(x, _)| x != id);
                r.persist(&self.root)?;
            } else if name == "host_exhaust" {
                if i + 1 != r.history.len() || r.state() != "retryable" {
                    return Ok(json!({"error":"not retryable"}));
                }
                r.no_fix = true;
                r.persist(&self.root)?;
            }
            return Ok(r.view(i));
        }
        Ok(json!({"error":"unknown task"}))
    }

    fn tick(&mut self, line: Option<&str>) -> io::Result<()> {
        self.advance(line, None)
    }
    fn advance(
        &mut self,
        line: Option<&str>,
        build: Option<&crate::provenance::Build>,
    ) -> io::Result<()> {
        let Some((id, _)) = self.pending.front() else {
            return Ok(());
        };
        let run = self.runs.get_mut(id).unwrap();
        let n = run.history.len() - 1;
        let t = run.current();
        let elapsed = self.since.elapsed();
        match t.state {
            Queued => {
                t.state = AwaitingApproval;
                t.approval =
                    json!({"task_id":t.task_id,"expires_ms":now()+60000,"decision":"pending"});
                if let Some(build) = build {
                    t.approval["build"] = json!(build);
                }
                eprintln!(
                    "{} benchmark {} | {} | approve {} or deny {} within 60s",
                    self.backend,
                    json!(t.request),
                    if let Some(build) = build {
                        format!(
                            "binary SHA-256 {}, {} >= {}",
                            build.sha256,
                            self.profile.metric,
                            self.profile.minimum.unwrap()
                        )
                    } else {
                        "fixed data".into()
                    },
                    t.task_id,
                    t.task_id
                );
            }
            AwaitingApproval => {
                if elapsed >= Duration::from_secs(60)
                    || now() >= t.approval["expires_ms"].as_u64().unwrap()
                {
                    t.approval["decision"] = json!("expired");
                    t.stop(TimedOut, "approval_expired");
                } else if line == Some(&format!("deny {}", t.task_id)) {
                    t.approval["decision"] = json!("denied");
                    t.stop(Failed, "permission_denied");
                } else if line == Some(&format!("approve {}", t.task_id)) {
                    t.approval["decision"] = json!("approved");
                    t.approval["approved_ms"] = json!(now());
                    t.state = Running;
                } else {
                    return Ok(());
                }
            }
            Running if self.backend == "mock" => {
                if elapsed >= Duration::from_secs(t.request.timeout_sec) {
                    t.stop(TimedOut, "attempt_timeout");
                } else if elapsed >= Duration::from_millis(self.profile.delay_ms) {
                    let p = &self.profile;
                    t.record(&self.root, p, json!(p.mock_values[n]), true)?;
                } else {
                    return Ok(());
                }
            }
            _ => unreachable!(),
        }
        run.persist(&self.root)?;
        self.since = Instant::now();
        if !run.last().active() {
            self.pending.pop_front();
        }
        Ok(())
    }
}

pub fn serve(dir: &str, file: &str) -> io::Result<()> {
    let base = Path::new(dir);
    let profile: Profile = serde_json::from_str(&ipc::load(Path::new(file))?)?;
    if !profile.valid() {
        return Err(io::Error::other("incomplete mock profile"));
    }
    let session = ipc::Session::start(base)?;
    let mut queue = Queue::load(base, profile)?;
    let rx = crate::host::terminal();
    eprintln!("Mock Host ready at {dir} | {}", queue.profile.profile);
    loop {
        let line = match rx.try_recv() {
            Ok(line) => Some(line),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => break,
        };
        queue.tick(line.as_deref().map(str::trim))?;
        let mut failure = None;
        session.poll(|req| {
            queue.call(req).unwrap_or_else(|e| {
                failure = Some(e);
                json!({"error":"storage failure"})
            })
        })?;
        if let Some(e) = failure {
            return Err(e);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (PathBuf, Queue) {
        let base = std::env::temp_dir().join(ipc::nonce().unwrap());
        mkdir(&base).unwrap();
        let mut p: Profile =
            serde_json::from_str(include_str!("../examples/mock-latency.json")).unwrap();
        assert!(p.valid());
        p.conditions["measurement"] = json!("");
        assert!(!p.valid());
        let p = serde_json::from_str(include_str!("../examples/mock-latency.json")).unwrap();
        let q = Queue::load(&base, p).unwrap();
        (base, q)
    }
    fn req(i: u32) -> Request {
        Request {
            version: 1,
            profile: "cpu-latency".into(),
            run_id: "r".into(),
            request_id: format!("req-{i}"),
            commit: format!("{i:040x}"),
            timeout_sec: 1,
        }
    }
    fn start(q: &mut Queue, i: u32) -> String {
        let v = q.submit(req(i)).unwrap();
        let id = v["task_id"].as_str().unwrap().to_string();
        q.tick(None).unwrap();
        q.tick(Some("approve other")).unwrap();
        assert_eq!(q.runs["r"].last().state, AwaitingApproval);
        q.tick(Some(&format!("approve {id}"))).unwrap();
        assert_eq!(q.runs["r"].last().state, Running);
        id
    }

    #[test]
    fn last_attempt_checked_before_limit() {
        for pass in [true, false] {
            let (base, mut q) = setup();
            if !pass {
                q.profile.mock_values[2] = 11.;
            }
            for i in 1..=3 {
                let id = start(&mut q, i);
                q.tick(None).unwrap();
                let v = q.submit(req(i)).unwrap();
                assert_eq!(v["task_id"], id);
                assert_eq!(v["state"], "succeeded");
                assert_eq!(
                    v["run_state"],
                    if i < 3 {
                        "retryable"
                    } else if pass {
                        "accepted"
                    } else {
                        "exhausted"
                    }
                );
                assert!(base.join(v["artifact"].as_str().unwrap()).is_file());
                let mut same = req(i);
                same.request_id = "another".into();
                assert!(q.submit(same).unwrap()["error"].is_string());
            }
            assert!(q.submit(req(4)).unwrap()["error"].is_string());
            assert_eq!(q.stats(None)["attempts"], 3);
            assert_eq!(q.stats(None)["first_pass_rate"], 0.);
            assert_eq!(q.stats(None)["final_pass_rate"], if pass { 1. } else { 0. });
            fs::remove_dir_all(base).unwrap();
        }
    }
    #[test]
    fn stops_and_recovery() {
        for mode in ["deny", "expire", "timeout", "cancel", "restart", "no_fix"] {
            let (base, mut q) = setup();
            let id = if matches!(mode, "deny" | "expire") {
                let id = q.submit(req(1)).unwrap()["task_id"]
                    .as_str()
                    .unwrap()
                    .to_string();
                q.tick(None).unwrap();
                if mode == "expire" {
                    q.since -= Duration::from_secs(61);
                }
                q.tick(Some(&format!(
                    "{} {id}",
                    if mode == "deny" { "deny" } else { "approve" }
                )))
                .unwrap();
                id
            } else {
                let id = start(&mut q, 1);
                match mode {
                    "timeout" => {
                        q.since -= Duration::from_secs(2);
                        q.tick(None).unwrap();
                    }
                    "restart" => (),
                    _ => {
                        if mode == "no_fix" {
                            q.tick(None).unwrap();
                        }
                        let tool = if mode == "no_fix" {
                            "host_exhaust"
                        } else {
                            "host_cancel"
                        };
                        q.call(json!({"name":tool,"arguments":{"task_id":id}}))
                            .unwrap();
                    }
                }
                id
            };
            let mut recovered = Queue::load(&base, q.profile).unwrap();
            assert!(recovered.pending.is_empty());
            let v = recovered.submit(req(1)).unwrap();
            assert_eq!(v["task_id"], id);
            assert_eq!(
                v["run_state"],
                match mode {
                    "cancel" => "cancelled",
                    "no_fix" => "exhausted",
                    _ => "blocked",
                }
            );
            assert_eq!(
                v["state"],
                match mode {
                    "cancel" => "cancelled",
                    "restart" => "interrupted",
                    "no_fix" => "succeeded",
                    "deny" => "failed",
                    _ => "timed_out",
                }
            );
            assert!(recovered.submit(req(2)).unwrap()["error"].is_string());
            fs::remove_dir_all(base).unwrap();
        }
    }
}
