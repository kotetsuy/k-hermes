// Loaded once by the Host. Neither MCP requests nor the working directory
// select a policy file.
use serde_json::Value;
use std::{collections::BTreeSet, fs, io, process::Command};

#[derive(Debug)]
pub struct Policy {
    pub jobs: crate::jobs::Settings,
    pub profiles: BTreeSet<String>,
    pub timeout: u64,
    pub min_gb_s: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Self { jobs: Default::default(), profiles: BTreeSet::new(), timeout: 600, min_gb_s: 0.0 }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "expected unique profiles: cpu-smoke,hip-benchmark")
}

impl Policy {
    pub fn parse(options: &[&str]) -> io::Result<Self> {
        match options {
            [] => Ok(Self::default()),
            ["--auto-approve", list] => {
                let mut policy = Self::default();
                for name in list.split(',') {
                    policy.add(name.trim())?;
                }
                Ok(policy)
            }
            ["--config", file] => {
                // Only the optional TOML loader needs Python. Use its isolated
                // standard library, without importing modules from the project.
                #[cfg(target_os = "macos")]
                let python = ["/opt/homebrew/bin/python3", "/usr/local/bin/python3"]
                    .into_iter().find(|p| std::path::Path::new(p).is_file())
                    .ok_or_else(|| io::Error::other("Homebrew Python 3.11+ required: brew install python"))?;
                #[cfg(not(target_os = "macos"))]
                let python = "/usr/bin/python3";
                let output = Command::new(python)
                    .args(["-I", "-S", "-c",
                        "import json,sys,tomllib; json.dump(tomllib.load(sys.stdin.buffer),sys.stdout,allow_nan=False)"])
                    .stdin(fs::File::open(file)?)
                    .output()?;
                if !output.status.success() {
                    return Err(io::Error::other("invalid TOML or missing Python 3.11+ tomllib"));
                }
                Self::from_value(serde_json::from_slice(&output.stdout)?)
            }
            _ => Err(io::Error::other("host DIR [--auto-approve PROFILE[,PROFILE] | --config FILE]")),
        }
    }

    fn add(&mut self, name: &str) -> io::Result<()> {
        if !matches!(name, "cpu-smoke" | "hip-benchmark") || !self.profiles.insert(name.into()) {
            return Err(invalid());
        }
        Ok(())
    }

    fn from_value(config: Value) -> io::Result<Self> {
        fn check_keys(value: &Value, keys: &[&str]) -> io::Result<()> {
            if !value.as_object().is_some_and(|m| m.keys().all(|k| keys.contains(&k.as_str()))) {
                return Err(io::Error::other("unknown key or missing configuration table"));
            }
            Ok(())
        }
        check_keys(&config, &["approval","limits","workspace","permissions"])?;
        let approval = &config["approval"];
        check_keys(approval, &["mode","auto_approve"])?;
        if approval["mode"] != "allowlist" {
            return Err(io::Error::other("approval.mode must be allowlist"));
        }
        let mut policy = Self::default();
        policy.jobs = crate::jobs::Settings::parse(&config)?;
        for name in approval["auto_approve"].as_array().ok_or_else(invalid)? {
            policy.add(name.as_str().ok_or_else(invalid)?)?;
        }
        if let Some(limits) = config.get("limits") {
            check_keys(limits, &["max_concurrent","timeout_sec","min_gb_s"])?;
            if let Some(min) = limits.get("min_gb_s") {
                policy.min_gb_s = min.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
                    .ok_or_else(||io::Error::other("min_gb_s must be nonnegative"))?;
            }
            if limits.get("max_concurrent").is_some_and(|n| n.as_u64() != Some(1)) {
                return Err(io::Error::other("max_concurrent must be 1"));
            }
            if let Some(timeout) = limits.get("timeout_sec") {
                policy.timeout = timeout.as_u64().filter(|n| (1..=3600).contains(n))
                    .ok_or_else(||io::Error::other("timeout_sec must be between 1 and 3600"))?;
            }
        }
        Ok(policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn explicit_only() {
        assert!(Policy::parse(&[]).unwrap().profiles.is_empty());
        for list in ["", "*", "cpu-smoke,", "cpu-smoke,cpu-smoke", "shell", "CPU-SMOKE"] {
            assert!(Policy::parse(&["--auto-approve",list]).is_err());
        }
        assert!(Policy::parse(&["--config","x","--auto-approve","cpu-smoke"]).is_err());
        assert_eq!(Policy::parse(&["--auto-approve","cpu-smoke,hip-benchmark"]).unwrap().profiles.len(),2);
    }

    #[test]
    fn rejects_invalid_config() {
        let base = json!({"approval":{"mode":"allowlist","auto_approve":["cpu-smoke"]}});
        for limits in [json!({"min_gb_s":-1}),json!({"min_gb_s":"0"}),json!({"max_concurrent":2}),json!({"timeout_sec":0}),
                       json!({"timeout_sec":3601}),json!({"unknown":true})] {
            let mut v = base.clone();
            v["limits"] = limits;
            assert!(Policy::from_value(v).is_err());
        }
        for bad in [json!({"mode":"all","auto_approve":[]}),json!({"mode":"allowlist","auto_approve":["*"]}),
                    json!({"mode":"allowlist","auto_approve":"cpu-smoke"})] {
            assert!(Policy::from_value(json!({"approval":bad})).is_err());
        }
    }
}
