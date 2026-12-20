mod approval;
mod team;
mod agent;
mod backend;
mod codex;
mod host;
mod ipc;
mod protocol;

use std::io;

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["agent", dir, prompt] => return agent::run(dir, prompt, false),
        ["team", dir, prompt] => return agent::run(dir, prompt, true),
        ["agent-mcp", dir, receipt] => return agent::serve(dir, receipt),
        ["codex-check"] => println!("{}", codex::check(None)?),
        ["codex-benchmark", dir, request] => println!("{}", codex::check(Some((dir, request)))?),
        ["capabilities"] => println!("{}", backend::capabilities()),
        ["run", profile] => match backend::execute(profile) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                println!("{}", serde_json::json!({"error": error}));
                std::process::exit(1)
            }
        },
        ["host", dir, options @ ..] => return host::serve(dir, approval::Policy::parse(options)?),
        ["mcp", dir] => return protocol::serve(dir),
        ["call", dir, name, arguments] => {
            let args: serde_json::Value = serde_json::from_str(arguments)?;
            let req = serde_json::json!({"name": name, "arguments": args});
            let reply = ipc::call(std::path::Path::new(dir), &req)?;
            println!("{reply}");
            if reply.get("error").is_some() {
                std::process::exit(1)
            }
        }
        _ => return Err(io::Error::other(
            "khermes team DIR PROMPT | agent DIR PROMPT | codex-check | codex-benchmark DIR REQUEST_ID | capabilities | run cpu-smoke|hip-benchmark | host DIR [--auto-approve PROFILES | --config FILE] | mcp DIR | call DIR TOOL JSON"
        )),
    }
    Ok(())
}
