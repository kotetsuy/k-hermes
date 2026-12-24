// Local compatibility check only. Never submit a turn or send repository data.
use serde_json::{json,Value};
use std::{fs,io::{self,BufReader,Write},process::{Command,Stdio},sync::mpsc,thread,time::{Duration,Instant}};

const MODEL:&str="gpt-6.3-astra";

pub fn check(job: Option<(&str, &str)>)->io::Result<Value>{
    let home=std::env::temp_dir().join(format!("khermes-codex-{}",std::process::id()));
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&home)?;
    let result=probe(&home, job);
    fs::remove_dir_all(home)?;
    result
}

fn probe(home:&std::path::Path, job: Option<(&str, &str)>)->io::Result<Value>{
    if let Some((dir, _)) = job {
        let command = serde_json::to_string(&std::env::current_exe()?)?;
        let path = serde_json::to_string(&fs::canonicalize(dir)?)?;
        fs::write(home.join("config.toml"), format!(
            "[mcp_servers.khermes]\ncommand = {command}\nargs = [\"mcp\", {path}]\n"
        ))?;
    }
    let mut server=Command::new("codex").arg("app-server").env("CODEX_HOME",home)
        .current_dir(home).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut input=server.stdin.take().unwrap();
    let mut output=BufReader::new(server.stdout.take().unwrap());
    let (tx,rx)=mpsc::sync_channel(8);
    thread::spawn(move || {
        while let Ok(Some(line))=crate::protocol::read(&mut output){
            if tx.send(line).is_err(){break}
        }
    });
    let deadline=Instant::now()+Duration::from_secs(if job.is_some(){150}else{20});
    let mut warnings=vec![];
    let result=(||->io::Result<Value>{
        let mut id=0;
        let mut request=|method:&str,params:Value|->io::Result<Value>{
            id+=1;
            writeln!(input,"{}",json!({"method":method,"params":params,"id":id}))?;
            loop {
                let line=rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|_|io::Error::other("app-server timeout or disconnect"))?;
                let v:Value=serde_json::from_str(&line)?;
                if v["method"]=="configWarning" {warnings.push(v["params"]["summary"].clone())}
                if v["id"]==id && v.get("method").is_none(){
                    if v.get("error").is_some(){return Err(io::Error::other(format!("{method} rejected")))}
                    if method=="initialize" {writeln!(input,"{}",json!({"method":"initialized"}))?}
                    return Ok(v["result"].clone())
                }
            }
        };
        request("initialize",json!({"clientInfo":{"name":"khermes","version":env!("CARGO_PKG_VERSION")}}))?;
        let mut cursor=Value::Null;
        let mut found=false;
        loop {
            let list=request("model/list",json!({"cursor":cursor,"limit":10}))?;
            found |= list["data"].as_array().is_some_and(|a|a.iter().any(|v|v["model"]==MODEL));
            cursor=list["nextCursor"].clone();
            if cursor.is_null(){break}
        }
        if !found {return Err(io::Error::other("model unavailable in catalog"))}
        let t=request("thread/start",json!({"model":MODEL,"sandbox":"read-only","approvalPolicy":"never","ephemeral":true}))?;
        if t["model"]!=MODEL || t["sandbox"]["type"]!="readOnly" || t["approvalPolicy"]!="never" || t["sandbox"]["networkAccess"]!=false
            || t["thread"]["id"].as_str().is_none() {
            return Err(io::Error::other("thread settings mismatch"))
        }
        let mut report=json!({"model":MODEL,"sandbox":t["sandbox"],"approvalPolicy":"never","thread_started":true,
            "turn_started":false});
        if let Some((_, request_id)) = job {
            let mut call = |tool: &str, args: Value| -> io::Result<Value> {
                let response = request("mcpServer/tool/call", json!({
                    "server":"khermes", "threadId":t["thread"]["id"],
                    "tool":tool, "arguments":args
                }))?;
                let text = response["content"][0]["text"].as_str()
                    .ok_or_else(||io::Error::other("missing MCP text"))?;
                let data: Value = serde_json::from_str(text)?;
                if response["isError"] == true || data.get("error").is_some() {
                    return Err(io::Error::other(format!("{tool}: {data}")));
                }
                Ok(data)
            };
            report["task"] = benchmark(request_id, &mut call)?;
        }
        report["warnings"]=json!(warnings);
        Ok(report)
    })();
    drop(input);
    let _=server.kill();
    server.wait()?;
    result
}

fn benchmark(
    request_id: &str,
    call: &mut impl FnMut(&str, Value) -> io::Result<Value>,
) -> io::Result<Value> {
    let caps = call("host_capabilities", json!({}))?;
    eprintln!("Host: {caps}");
    let profile=match caps["os"].as_str() {
        Some("macos")=>"metal-copy",
        Some("linux")=>"hip-benchmark",
        _=>return Err(io::Error::other("unsupported Host OS")),
    };
    let mut task = call("host_benchmark", json!({
        "profile":profile, "request_id":request_id, "timeout_sec":30
    }))?;
    let id = task["task_id"].as_str()
        .ok_or_else(|| io::Error::other("missing task_id"))?.to_owned();
    let mut previous = String::new();
    let start = Instant::now();
    loop {
        if task["request_id"] != request_id || task["task_id"] != id
            || task["profile"] != profile {
            return Err(io::Error::other("Host task identity mismatch"));
        }
        let state = task["state"].as_str().unwrap_or("");
        if state != previous {
            eprintln!("{request_id} / {id}: {state}");
            previous = state.to_owned();
        }
        match state {
            "succeeded" if crate::agent::verified(&task) => return Ok(task),
            "queued" | "awaiting_approval" | "running" => (),
            _ => return Err(io::Error::other(format!("{profile} verification failed: {task}"))),
        }
        if start.elapsed() >= Duration::from_secs(115) {
            return Err(io::Error::other(format!("wait expired; check host_status for {id}")));
        }
        thread::sleep(Duration::from_millis(400));
        task = call("host_status", json!({"task_id":id}))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_selects_metal_and_checks_readback() {
        for verified in [true,false] {
            let result=benchmark("mac", &mut |name,args| match name {
                "host_capabilities"=>Ok(json!({"os":"macos"})),
                "host_benchmark"=>{
                    assert_eq!(args["profile"],"metal-copy");
                    Ok(json!({"task_id":"metal","request_id":"mac","profile":"metal-copy","state":"succeeded",
                        "result":{"verified":verified,"bytes_per_copy":16777216,"iterations":32,
                            "elapsed_ns":10000000,"copy_GB_s":53.6870912}}))
                }
                _=>panic!("unexpected tool"),
            });
            assert_eq!(result.is_ok(),verified);
        }
    }

    #[test]
    fn accepts_only_matching_verified_hip_results() {
        for (id, state, verified, expected) in [
            ("task1", "succeeded", true, true),
            ("task1", "succeeded", false, false),
            ("task1", "failed", true, false),
            ("task1", "cancelled", false, false),
            ("task1", "timed_out", false, false),
            ("task2", "succeeded", true, false),
        ] {
            let mut calls = Vec::new();
            let result = benchmark("test", &mut |name, args| {
                calls.push(name.to_owned());
                match name {
                    "host_capabilities" => Ok(json!({"os":"linux"})),
                    "host_benchmark" => {
                        assert_eq!(args["profile"], "hip-benchmark");
                        Ok(json!({"task_id":"task1","request_id":"test",
                            "profile":"hip-benchmark","state":"awaiting_approval"}))
                    }
                    "host_status" => {
                        assert_eq!(args["task_id"], "task1");
                        Ok(json!({"task_id":id,"request_id":"test","profile":"hip-benchmark",
                            "state":state,"result":{"verified":verified,"fill_GB_s":10.0}}))
                    }
                    _ => panic!("unexpected tool"),
                }
            });
            assert_eq!(result.is_ok(), expected);
            assert_eq!(calls, ["host_capabilities","host_benchmark","host_status"]);
        }
    }
}
