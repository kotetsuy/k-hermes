use serde_json::{json,Value};
use std::io::{self,BufRead,Read};

pub fn read(input:&mut impl BufRead) -> io::Result<Option<String>> {
    let mut line=String::new();
    if input.take(65537).read_line(&mut line)?==0 {return Ok(None)}
    if line.len()>65536 {return Err(io::Error::other("message too large"))}
    Ok(Some(line))
}

fn tools() -> Value {
    let id=json!({"type":"string","pattern":"^[a-zA-Z0-9_-]{1,64}$"});
    let mut list=vec![];
    for (name,desc,profile) in [
        ("host_capabilities","Check OS and device access",None),
        ("host_execute","Queue a fixed CPU checksum test",Some("cpu-smoke")),
        ("host_benchmark","Queue a verified HIP memory fill benchmark",Some("hip-benchmark")),
        ("host_status","Read a task state and result",None),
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
    json!({"tools":list})
}

pub fn serve(path:&str)->io::Result<()> {

    dispatch(tools(), |params| {
        crate::ipc::call(std::path::Path::new(path),params)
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
