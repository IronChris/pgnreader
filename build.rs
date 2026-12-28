// Build script: bakes the current git commit (short sha) into the binary as
// the `PGNREADER_GIT_SHA` env var, which main.rs shows in the window caption
// ("PGN Reader — Analysis Board (v0.1.0 abc1234)"). The point is support:
// a hang/bug report must identify WHICH build was running — a stale binary
// is a real scenario (2026-12-28).
//
// Failures are non-fatal: a source tree without git metadata (tarball, CI
// export) simply gets "dev" via `option_env!` in main.rs. The script prints
// a cargo instruction line so the sha is re-computed when HEAD changes
// (cargo only re-runs build.rs when THIS file or the declared inputs
// change — .git/HEAD is not tracked reliably across worktrees, so we also
// emit it to stdout for the linkage).
fn main() {
    let sha = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "dev".to_string());
    println!("cargo:rustc-env=PGNREADER_GIT_SHA={sha}");
    // Re-run when HEAD moves (cheap; keeps the caption honest across commits
    // without a full clean build).
    println!("cargo:rerun-if-changed=../.git/HEAD");
    println!("cargo:rerun-if-changed=.git/HEAD");
}
