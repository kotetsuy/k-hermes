// Only available to manually approved jobs. Never pass model text to a shell.
use serde_json::{json, Value};
use std::{
    io,
    path::{Component, Path, PathBuf},
    process::Command,
};

pub const DEVELOPER: &str = "/Applications/Xcode.app/Contents/Developer";

pub fn tool() -> Value {
    json!({"name":"xcode","description":"Native Xcode on Mac. version, devices, list (project), build (project and scheme, Debug for iPhone, optional device UDID and user-specified team ID for this build only, products in .kh-derived/Build/Products/Debug-iphoneos), install (device ID and relative app path, only if explicitly requested). Use relative paths.",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["action"],
            "properties":{"action":{"type":"string","enum":["version","devices","list","build","install"]},
                "project":{"type":"string"},"scheme":{"type":"string"},"team":{"type":"string","pattern":"^[A-Z0-9]{10}$"},"device":{"type":"string"},"app":{"type":"string"}}}})
}

fn invalid() -> io::Error {
    io::Error::other("invalid Xcode arguments or path outside workspace")
}

fn child(root: &Path, value: &str) -> io::Result<PathBuf> {
    let relative = Path::new(value);
    if !relative
        .components()
        .all(|p| matches!(p, Component::Normal(_) | Component::CurDir))
    {
        return Err(invalid());
    }
    let path = root.join(relative).canonicalize()?;
    if !path.starts_with(root) || !path.is_dir() || path == root {
        return Err(invalid());
    }
    Ok(path)
}

pub fn command(root: &Path, args: &Value) -> io::Result<Command> {
    let field = |key: &str| {
        args[key]
            .as_str()
            .filter(|s| {
                !s.trim().is_empty() && !s.starts_with('-') && !s.chars().any(char::is_control)
            })
            .ok_or_else(invalid)
    };
    let device = || {
        let id = field("device")?;
        id.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            .then_some(id)
            .ok_or_else(invalid)
    };
    let action = field("action")?;
    let mut cmd = Command::new("/usr/bin/xcrun");
    cmd.current_dir(root)
        .env("DEVELOPER_DIR", DEVELOPER)
        .env_remove("SDKROOT")
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    let count = match action {
        "version" => {
            cmd.args(["xcodebuild", "-version"]);
            1
        }
        "devices" => {
            cmd.args(["devicectl", "list", "devices"]);
            1
        }
        "install" => {
            let app = child(root, field("app")?)?;
            if app.extension().is_none_or(|s| s != "app") {
                return Err(invalid());
            }
            cmd.args([
                "devicectl",
                "device",
                "install",
                "app",
                "--device",
                device()?,
            ])
            .arg(app);
            3
        }
        "list" | "build" => {
            let project = child(root, field("project")?)?;
            let flag = match project.extension().and_then(|s| s.to_str()) {
                Some("xcodeproj") => "-project",
                Some("xcworkspace") => "-workspace",
                _ => return Err(invalid()),
            };
            cmd.args(["xcodebuild", flag]).arg(project);
            if action == "list" {
                cmd.arg("-list");
                2
            } else {
                let derived = root.join(".kh-derived");
                if derived.is_symlink() {
                    return Err(invalid());
                }
                let target = if args.get("device").is_some() {
                    format!("platform=iOS,id={}", device()?)
                } else {
                    "generic/platform=iOS".into()
                };
                cmd.args([
                    "-quiet",
                    "-scheme",
                    field("scheme")?,
                    "-configuration",
                    "Debug",
                    "-destination",
                    &target,
                    "-derivedDataPath",
                ])
                .arg(derived);
                let mut fields = 3 + usize::from(args.get("device").is_some());
                if args.get("team").is_some() {
                    let team = field("team")?;
                    if team.len() != 10
                        || !team
                            .bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                    {
                        return Err(io::Error::other(
                            "expected a 10-character Apple Development Team ID",
                        ));
                    }
                    cmd.arg(format!("DEVELOPMENT_TEAM={team}"));
                    fields += 1;
                }
                cmd.arg("build");
                fields
            }
        }
        _ => return Err(invalid()),
    };
    if args.as_object().is_none_or(|m| m.len() != count) {
        return Err(invalid());
    }
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn restricts_native_arguments() -> io::Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(crate::ipc::nonce()?);
        fs::create_dir(&root)?;
        fs::create_dir(root.join("Sample App.xcodeproj"))?;
        fs::create_dir(root.join("Sample.app"))?;
        symlink(root.parent().unwrap(), root.join("escape.app"))?;
        let mut build = json!({"action":"build","project":"Sample App.xcodeproj","scheme":"Sample App","device":"A-1"});
        assert!(!command(&root, &build)?
            .get_args()
            .any(|a| a.to_string_lossy().starts_with("DEVELOPMENT_TEAM=")));
        build["team"] = json!("AB1234CD56");
        assert!(command(&root, &build)?
            .get_args()
            .any(|a| a == "DEVELOPMENT_TEAM=AB1234CD56"));
        build["team"] = json!("A B=1");
        assert!(command(&root, &build).is_err());
        for args in [
            json!({"action":"build","project":"Sample App.xcodeproj","scheme":"Sample App"}),
            json!({"action":"install","device":"A-1","app":"Sample.app"}),
        ] {
            assert_eq!(command(&root, &args)?.get_program(), "/usr/bin/xcrun");
        }
        for args in [
            json!({"action":"install","device":"A-1","app":"escape.app"}),
            json!({"action":"install","device":"--help","app":"Sample.app"}),
            json!({"action":"build","scheme":"-help","project":"Sample App.xcodeproj"}),
            json!({"action":"devices","extra":"-help"}),
            json!({"action":"run"}),
        ] {
            assert!(command(&root, &args).is_err());
        }
        fs::remove_dir_all(root)
    }

    #[test]
    #[ignore = "requires full Xcode and access to CoreDevice"]
    fn native_tools() -> io::Result<()> {
        for action in ["version", "devices"] {
            let output = command(Path::new("/"), &json!({"action":action}))?.output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let text = String::from_utf8_lossy(&output.stdout);
            if action == "version" {
                assert!(text.contains("Xcode"));
                println!("{text}");
            } else {
                println!("iPhone listed: {}", text.contains("iPhone"));
            }
        }
        Ok(())
    }
}
