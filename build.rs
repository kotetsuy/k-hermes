use std::{collections::BTreeSet, fs, path::Path, process::Command};

fn git(args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("/usr/bin/git")
        .arg("--no-replace-objects")
        .args(args)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}
fn line(args: &[&str]) -> Option<String> {
    Some(String::from_utf8(git(args)?).ok()?.trim().to_owned())
}

fn files(path: &Path, paths: &mut BTreeSet<String>) -> Option<()> {
    let kind = path.symlink_metadata().ok()?.file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path).ok()? {
            files(&entry.ok()?.path(), paths)?;
        }
    } else if kind.is_file() {
        paths.insert(path.to_str()?.to_owned());
    } else {
        return None;
    }
    Some(())
}

// Compare raw build inputs with immutable blobs. Do not rely on the index,
// timestamps, assume-unchanged flags, or an environment-supplied revision.
fn revision() -> Option<String> {
    let roots = ["Cargo.toml", "Cargo.lock", "build.rs", "src"];
    for path in roots {
        println!("cargo:rerun-if-changed={path}");
    }
    let mut refs = vec!["HEAD".to_owned(), "packed-refs".to_owned()];
    if let Some(branch) = line(&["symbolic-ref", "-q", "HEAD"]) {
        refs.push(branch);
    }
    for name in refs {
        let path = line(&["rev-parse", "--git-path", &name])?;
        if name != "packed-refs" || Path::new(&path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let sha = line(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut local = BTreeSet::new();
    for path in roots {
        files(Path::new(path), &mut local)?;
    }
    let tree = git(&[
        "ls-tree",
        "-r",
        "-z",
        &sha,
        "--",
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "src",
    ])?;
    for item in tree.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        let (meta, path) = std::str::from_utf8(item).ok()?.split_once('\t')?;
        let (mode, blob) = meta.split_once(" blob ")?;
        if !matches!(mode, "100644" | "100755")
            || !local.remove(path)
            || git(&["cat-file", "blob", blob])? != fs::read(path).ok()?
        {
            return None;
        }
    }
    local.is_empty().then_some(sha)
}

fn main() {
    let commit = revision().unwrap_or_else(|| {
        println!("cargo:warning=Unverified source tree: persistent GPU benchmarks are disabled");
        String::new()
    });
    println!("cargo:rustc-env=KH_BUILD_COMMIT={commit}");
    metal();
}

#[cfg(target_os = "macos")]
fn metal() {
    use std::{env, path::PathBuf, process::Command};
    println!("cargo:rerun-if-changed=src/metal.m");
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "macos" {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let obj = out.join("metal.o");
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        _ => panic!("unsupported macOS architecture"),
    };
    assert!(Command::new("/usr/bin/clang")
        .args([
            "-arch",
            arch,
            "-fobjc-arc",
            "-O2",
            "-c",
            "src/metal.m",
            "-o"
        ])
        .arg(&obj)
        .status()
        .unwrap()
        .success());
    println!("cargo:rustc-link-arg={}", obj.display());
    println!("cargo:rustc-link-lib=framework=Metal");
    println!("cargo:rustc-link-lib=framework=Foundation");
    println!("cargo:rustc-link-lib=objc");
}
#[cfg(not(target_os = "macos"))]
fn metal() {}
