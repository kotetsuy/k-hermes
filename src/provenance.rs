use crate::backend;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs::File, io, process::Command};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub commit: String,
    pub sha256: String,
}

impl Build {
    pub fn current() -> io::Result<Self> {
        let commit = env!("KH_BUILD_COMMIT");
        if commit.is_empty() {
            return Err(io::Error::other("unverified source tree"));
        }
        #[cfg(target_os = "linux")]
        let binary = File::open("/proc/self/exe")?;
        #[cfg(not(target_os = "linux"))]
        let binary = File::open(std::env::current_exe()?)?;
        #[cfg(target_os = "macos")]
        let mut hash = Command::new("/usr/bin/shasum");
        #[cfg(target_os = "macos")]
        hash.args(["-a", "256"]);
        #[cfg(not(target_os = "macos"))]
        let mut hash = Command::new("/usr/bin/sha256sum");
        let out = hash.env_clear().current_dir("/").stdin(binary).output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let digest = text.split_whitespace().next().unwrap_or("");
        if !out.status.success()
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(io::Error::other("cannot identify binary"));
        }
        Ok(Self {
            commit: commit.into(),
            sha256: digest.into(),
        })
    }
}

// The worker independently checks its own executable before entering the GPU backend.
pub fn run(profile: &str, commit: &str, sha256: &str) -> Result<Value, String> {
    let build = Build::current().map_err(|_| "unverified_build")?;
    if build.commit != commit || build.sha256 != sha256 {
        return Err("binary_mismatch".into());
    }
    let mut result = backend::execute(profile)?;
    result["build"] = json!(build);
    Ok(result)
}
