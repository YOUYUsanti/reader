use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-env-changed=READER_BUILD_SHA");
    println!("cargo:rerun-if-env-changed=READER_BUILD_UTC");
    println!("cargo:rerun-if-changed=.git/HEAD");

    let sha = std::env::var("READER_BUILD_SHA")
        .ok()
        .or_else(|| std::env::var("GITHUB_SHA").ok())
        .map(|v| v.trim().chars().take(7).collect::<String>())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "--short", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string());

    let utc = std::env::var("READER_BUILD_UTC")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "local".to_string());

    println!("cargo:rustc-env=READER_BUILD_SHA={sha}");
    println!("cargo:rustc-env=READER_BUILD_UTC={utc}");
}
