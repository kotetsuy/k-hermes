#[cfg(target_os="macos")]
mod xcode;
mod directory;
mod executor;
mod jobs;
mod approval;
mod team;
mod agent;
mod backend;
mod codex;
mod host;
mod contract;
mod run_state;
mod validator;
mod ipc;
mod isolation;
mod protocol;
mod provenance;

use std::io;

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["chat"] => {
            let global=directory::bridge()?;
            let dir=if global.join("host.session").exists() || directory::config()?.exists() {
                global
            } else { std::path::PathBuf::from(".khermes/bridge") };
            return chat(dir.to_str().ok_or_else(||io::Error::other("invalid bridge path"))?);
        }
        ["chat",dir] => return chat(dir),
        ["sandbox-check",dir] => return executor::check(std::path::Path::new(dir)),
        ["workspace-mcp",dir] => return executor::serve(std::path::Path::new(dir)),
        ["agent", dir, prompt] => return agent::run(dir, prompt, false),
        ["develop", rest @ ..] => {
            use std::os::unix::process::CommandExt;
            return Err(std::process::Command::new("python3")
                .args(["-I", "-c", include_str!("develop.py")]).args(rest).exec());
        }
        ["team", dir, prompt] => return agent::run(dir, prompt, true),
        ["agent-mcp", dir, receipt] => return agent::serve(dir, receipt),
        ["codex-check"] => println!("{}", codex::check(None)?),
        ["codex-benchmark", dir, request] => println!("{}", codex::check(Some((dir, request)))?),
        ["capabilities"] => println!("{}", backend::capabilities()),
        ["build-info"] => println!("{}",serde_json::json!(provenance::Build::current()?)),
        ["run",profile] => print_worker(backend::execute(profile)),
        ["run-verified",profile,commit,sha256] => print_worker(provenance::run(profile,commit,sha256)),
        ["mock-host", dir, profile] => return run_state::serve(dir, profile),
        ["mock-mcp", dir] => return protocol::dispatch(contract::tools(), |params| {
            let req=serde_json::json!({"name":params["name"],"arguments":params["arguments"],"mock":true});
            ipc::call(std::path::Path::new(dir),&req)
        }),
        ["host"] => {
            use std::os::unix::fs::DirBuilderExt;
            let dir=directory::bridge()?;
            std::fs::DirBuilder::new().mode(0o700).recursive(true).create(&dir)?;
            let config=directory::config()?;
            let path=config.to_str().ok_or_else(||io::Error::other("invalid config path"))?;
            let policy=approval::Policy::parse(&["--config",path])?;
            return host::serve(dir.to_str().unwrap(),policy);
        }
        ["host", dir, options @ ..] => return host::serve(dir, approval::Policy::parse(options)?),
        ["check-hidden-bridge", dir] => return isolation::check_hidden(std::path::Path::new(dir)),
        ["mcp", dir] => return protocol::serve(dir,None,false),
        ["mcp", dir, "--binding", id] => return protocol::serve(dir,Some(id),false),
        ["mcp", dir, "--main-only"] => return protocol::serve(dir,None,true),
        ["mcp", dir, "--main-only", "--binding", id] => return protocol::serve(dir,Some(id),true),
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
            "khermes build-info | mock-host DIR PROFILE.json | mock-mcp DIR | [chat [DIR]] | sandbox-check DIR | develop GOAL [FILE...] [--context FILE] [--gpu] | team DIR PROMPT | agent DIR PROMPT | codex-check | codex-benchmark DIR REQUEST_ID | capabilities | run cpu-smoke|hip-benchmark|metal-copy | host [DIR [--auto-approve PROFILES | --config FILE]] | mcp DIR [--main-only] | call DIR TOOL JSON"
        )),
    }
    Ok(())
}

fn print_worker(result:Result<serde_json::Value,String>) {
    match result {
        Ok(v)=>println!("{v}"),
        Err(error)=>{
            println!("{}",serde_json::json!({"error":error}));
            std::process::exit(1)
        }
    }
}

fn chat(dir:&str) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let dir=std::fs::canonicalize(dir)?;
    let profile=isolation::profile(&dir)?;
    isolation::preflight(&dir,&profile)?;
    let capabilities=ipc::call(&dir,&serde_json::json!({"name":"host_capabilities","arguments":{}}))?;
    eprintln!("K-Hermes {} | Host: {capabilities}",env!("CARGO_PKG_VERSION"));
    let exe=serde_json::to_string(&std::env::current_exe()?)?;
    let dynamic=capabilities["host_tasks"]["mode"]=="current_directory";
    let args=if dynamic {
        let id=directory::register(&dir)?;
        serde_json::json!(["mcp",dir,"--main-only","--binding",id])
    } else { serde_json::json!(["mcp",dir,"--main-only"]) };
    let instructions="Only the Main thread may call khermes. Subagents must return findings to Main. Use khermes for requests about the real Host. Inspect host_capabilities before choosing a workspace. The selected workspace is already the working directory. Do not prepend its name to paths or request a same-named child directory. For free-form Host tasks use host_task, then poll host_status until terminal and report host_result. For a follow-up use host_continue with the last successful task_id. Use unique request_id values. Never claim execution before success. Do not substitute a local shell for Host operations. For Rust implementation, fixes or test changes in a Git repository with Cargo.toml and Cargo.lock, when host_tasks.develop is ask, use host_task with capabilities [\"workspace_write\",\"develop\"] and the user's goal. The Host automatically selects files and 0 to 8 Subs. Do not ask the user to select files or worker count. Do not start additional workers yourself. For questions, reviews without edits, builds only and non-Rust tasks use the usual workflow. Report the development run directory, sub_count, test outcome and detached commit. Never claim it was merged. Do not retry a refused or failed development request through another tool.";
    let instructions=if dynamic {
        format!("{instructions} This chat is bound to the launch directory. Use host_task for file creation, editing, builds and execution. Omit workspace. Include workspace_write in capabilities for file creation and edits, gpu only as needed. Use paths relative to the launch directory.")
    } else { instructions.to_owned() };
    let mut cmd=std::process::Command::new("codex");
    cmd.args(profile).args(["--no-daemon","--model","gpt-6.3-astra","--ask-for-approval","never",
        "-c","agents.max_concurrent_threads_per_session=8",
        "-c","mcp_servers.khermes.required=true"])
        .arg("-c").arg(format!("mcp_servers.khermes.command={exe}"))
        .arg("-c").arg(format!("mcp_servers.khermes.args={args}"))
        .arg("-c").arg(format!("developer_instructions={}",serde_json::to_string(&instructions)?));
    Err(cmd.exec())
}
