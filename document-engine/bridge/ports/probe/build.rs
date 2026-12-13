use std::{env, process::Command};
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
fn main() {
    println!(
        "cargo:rustc-env=PLIEGO_BUILD_TARGET={}",
        env::var("TARGET").unwrap()
    );
    println!("cargo:rerun-if-env-changed=PLIEGO_SOURCE_COMMIT");
    let commit = env::var("PLIEGO_SOURCE_COMMIT")
        .ok()
        .or_else(|| git(&["rev-parse", "--verify", "HEAD"]))
        .unwrap_or_default();
    assert!(
        commit.len() == 40
            && commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Build from the Pliego Git tree or provide the 40-hex PLIEGO_SOURCE_COMMIT"
    );
    println!("cargo:rustc-env=PLIEGO_SOURCE_COMMIT={commit}");
    let mut paths = vec!["HEAD".to_owned(), "packed-refs".to_owned()];
    paths.extend(git(&["symbolic-ref", "-q", "HEAD"]));
    for path in paths {
        if let Some(name) = git(&["rev-parse", "--git-path", &path]) {
            println!("cargo:rerun-if-changed={name}");
        }
    }
}
