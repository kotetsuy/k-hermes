use crate::contract::{Profile, Request};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    task_id: String,
    commit: String,
    profile: String,
    conditions: Value,
    correct: bool,
    metrics: std::collections::BTreeMap<String, f64>,
}

fn read(path: &Path) -> io::Result<Evidence> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a file"));
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(io::Error::other("oversize"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

// Never echo arbitrary strings or parse errors from untrusted evidence.
pub fn check(
    path: &Path,
    request: &Request,
    id: &str,
    spec: &Profile,
    success: bool,
    exit: i32,
) -> Value {
    let failure = |name: &str, expected: Value, actual: Value| {
        json!({"passed":false,"retryable":false,
        "check":name,"expected":expected,"actual":actual})
    };
    if !success || exit != 0 {
        return failure("execution", json!([true, 0]), json!([success, exit]));
    }
    let Ok(data) = read(path) else {
        return failure(
            "artifact",
            json!("valid benchmark.json"),
            json!("missing or invalid"),
        );
    };
    for (key, matches, expected) in [
        ("task_id", data.task_id == id, json!(id)),
        (
            "commit",
            data.commit == request.commit,
            json!(request.commit),
        ),
        (
            "profile",
            data.profile == request.profile,
            json!(request.profile),
        ),
        (
            "conditions",
            data.conditions == spec.conditions,
            spec.conditions.clone(),
        ),
    ] {
        if !matches {
            return failure(key, expected, json!("mismatch"));
        }
    }
    let Some(&actual) = data.metrics.get(&spec.metric).filter(|v| v.is_finite()) else {
        return failure(&spec.metric, json!("finite number"), Value::Null);
    };
    if !data.correct {
        return json!({"passed":false,"retryable":true,"check":"correctness","expected":true,"actual":false});
    }
    let passed = match (spec.minimum, spec.maximum) {
        (Some(min), None) => actual >= min,
        (None, Some(max)) => actual <= max,
        _ => false,
    };
    json!({"passed":passed,"retryable":!passed,"check":spec.metric,"expected":{"minimum":spec.minimum,"maximum":spec.maximum},"actual":actual,"correct":true})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn evidence_boundaries() {
        let dir = std::env::temp_dir().join(crate::ipc::nonce().unwrap());
        fs::create_dir(&dir).unwrap();
        let path = dir.join("benchmark.json");
        let req = Request {
            version: 1,
            run_id: "r".into(),
            request_id: "q".into(),
            profile: "hip-benchmark".into(),
            commit: "a".repeat(40),
            timeout_sec: 10,
        };
        let spec: Profile =
            serde_json::from_str(include_str!("../examples/mock-fps.json")).unwrap();
        let test = |ok, code| check(&path, &req, "t", &spec, ok, code)["passed"] == true;
        assert!(!test(true, 0));
        for invalid in ["{", "{}", &" ".repeat(4097)] {
            fs::write(&path, invalid).unwrap();
            assert!(!test(true, 0));
        }
        let good = json!({"task_id":"t","commit":req.commit,"profile":req.profile,"conditions":spec.conditions,"correct":true,"metrics":{"fps":200.0}});
        for (field, value) in [
            ("fps", json!(199.9)),
            ("fps", json!("NaN")),
            ("fps", Value::Null),
            ("commit", json!("b".repeat(40))),
            ("task_id", json!("other")),
            ("profile", json!("other")),
            ("conditions", json!({})),
            ("correct", json!(false)),
        ] {
            let mut bad = good.clone();
            if field == "fps" {
                bad["metrics"][field] = value;
            } else {
                bad[field] = value;
            }
            fs::write(&path, bad.to_string()).unwrap();
            assert!(!test(true, 0), "{field}");
        }
        let mut missing = good.clone();
        missing["metrics"].as_object_mut().unwrap().remove("fps");
        fs::write(&path, missing.to_string()).unwrap();
        assert!(!test(true, 0));
        fs::write(&path, good.to_string()).unwrap();
        assert!(!test(false, 0));
        assert!(!test(true, 1));
        assert!(test(true, 0));
        fs::remove_dir_all(dir).unwrap();
    }
}
