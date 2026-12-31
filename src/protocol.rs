use serde_json::{json,Value};
use std::io::{self,BufRead,Read};

pub fn read(input:&mut impl BufRead) -> io::Result<Option<String>> {
    let mut line=String::new();
    if input.take(65537).read_line(&mut line)?==0 {return Ok(None)}
    if line.len()>65536 {return Err(io::Error::other("message too large"))}
    Ok(Some(line))
}

fn tools(bound:bool) -> Value {
    let id=json!({"type":"string","pattern":"^[a-zA-Z0-9_-]{1,64}$"});
    let mut list=vec![];
    for (name,desc,profile) in [
        ("host_capabilities","Check OS and device access",None),
        ("host_execute","Queue a fixed CPU checksum test",Some("cpu-smoke")),
        ("host_benchmark","Queue a fixed GPU test. Include version, run_id, commit and timeout_sec for persistent manually approved attempts. Use host_capabilities.benchmark.build.commit for the K-Hermes binary. Verify run_state accepted, commit_verified and latest_commit.",Some(if cfg!(target_os="macos") {"metal-copy"} else {"hip-benchmark"})),
        ("host_exhaust","Stop a retryable benchmark using its latest task_id",None),
        ("host_status","Read a task state and result",None),
        ("host_result","Read the final report and command status by task_id",None),
        ("host_cancel","Cancel a pending or running task",None)] {
        let (properties,required)=match profile {
            Some(p)=>(json!({"request_id":id,"profile":{"type":"string","enum":[p]},
                "timeout_sec":{"type":"integer","minimum":1,"maximum":600}}),json!(["request_id","profile"])),
            None if name=="host_capabilities"=>(json!({}),json!([])),
            _=>(json!({"task_id":id}),json!(["task_id"]))
        };
        list.push(json!({"name":name,"description":desc,"inputSchema":{"type":"object",
            "additionalProperties":false,"properties":properties,"required":required}}));
    }
    let benchmark=list.iter_mut().find(|tool|tool["name"]=="host_benchmark").unwrap();
    let schema=&mut benchmark["inputSchema"];
    let persistent=crate::contract::benchmark_fields();
    for key in ["version","run_id","commit"] {
        schema["properties"][key]=persistent[key].clone();
    }
    schema["oneOf"]=json!([
        {"not":{"anyOf":[{"required":["version"]},{"required":["run_id"]},{"required":["commit"]}]}},
        {"required":["version","run_id","commit","timeout_sec"],"properties":{"request_id":persistent["request_id"]}}
    ]);
    for (name, description) in [
        ("host_task","Delegate work to Host. For Rust code changes use capabilities [workspace_write, develop] with just the goal. The Host plans files and worker count, tests a detached commit and leaves the original branch unchanged. First check host_capabilities for workspace names. For native Xcode builds, signing or iPhone deployment request both workspace_write and xcode if xcode is ask. Requires manual Host approval. Request gpu only as needed. Poll host_status until terminal, then read host_result."),
        ("host_continue","Continue a successful host_task by task_id with its workspace, permissions and last report. Supply a NEW request_id. Poll host_status for the new task.")
    ] {
        let mut props=json!({"task":{"type":"string","minLength":1,"maxLength":4096},
            "request_id":id,"timeout_sec":{"type":"integer","minimum":1,"maximum":3600}});
        let key=if name=="host_task" {
            if !bound {props["workspace"]=json!({"type":"string","description":"Workspace name only. It is already the working directory. Use root-relative paths in task without repeating the workspace name."});}
            props["capabilities"]=json!({"type":"array","uniqueItems":true,"items":{"type":"string","enum":["workspace_write","gpu","xcode","develop"]}});
            "workspace"
        } else {
            props["task_id"]=id.clone();
            "task_id"
        };
        let required=if bound && name=="host_task" {json!(["request_id","task"])} else {json!(["request_id","task",key])};
        list.push(json!({"name":name,"description":description,
            "inputSchema":{"type":"object","properties":props,"additionalProperties":false,
                "required":required}}));
    }
    json!({"tools":list})
}

pub fn serve(path:&str, binding:Option<&str>, main_only:bool)->io::Result<()> {
    let list=tools(binding.is_some());
    let names:Vec<_>=list["tools"].as_array().unwrap().iter().map(|t| t["name"].clone()).collect();
    dispatch(list, |params| {
        let codex = params["_meta"].get("x-codex-turn-metadata").is_some();
        if main_only || codex {
            crate::isolation::require_main(params)?;
        }
        if !names.contains(&params["name"]) {return Err(io::Error::other("unknown MCP tool"));}
        let mut req=json!({"name":params["name"],"arguments":params.get("arguments").cloned().unwrap_or(json!({}))});
        // Standalone MCP also accepts non-Codex clients. They cannot opt in to
        // automatic execution by adding an argument to a tool request.
        if !codex { req["manual_only"]=json!(true); }
        if let Some(id)=binding {
            req["binding"]=json!(id);
            if req["name"]=="host_task" {
                let args=req["arguments"].as_object_mut().ok_or_else(||io::Error::other("invalid arguments"))?;
                if args.contains_key("workspace") {return Err(io::Error::other("workspace is already bound"));}
                args.insert("workspace".to_owned(),json!("current"));
            }
        }
        crate::ipc::call(std::path::Path::new(path),&req)
    })
}

pub fn dispatch(list: Value, mut call: impl FnMut(&Value) -> io::Result<Value>) -> io::Result<()> {
    let mut input=io::stdin().lock();
    let mut ready=false;
    while let Some(line)=read(&mut input)? {
        let msg:Value=match serde_json::from_str(&line) {
            Ok(v)=>v,
            Err(_)=>{println!("{}",json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}));continue}
        };
        if msg.get("id").is_none() {continue}
        let mut reply=json!({"jsonrpc":"2.0","id":msg["id"]});
        match msg["method"].as_str().unwrap_or("") {
            "initialize"=>{
                ready=true;
                reply["result"]=json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},
                    "serverInfo":{"name":"khermes","version":env!("CARGO_PKG_VERSION")}})
            }
            "tools/list" if ready=>reply["result"]=list.clone(),
            "tools/call" if ready=>{
                let result=call(&msg["params"]).unwrap_or_else(|e|json!({"error":e.to_string()}));
                reply["result"]=json!({"isError":result.get("error").is_some(),
                    "content":[{"type":"text","text":result.to_string()}]});
            }
            _=>reply["error"]=json!({"code":-32601,"message":"Unknown method or not initialized"})
        }
        println!("{reply}");
    }
    Ok(())
}
