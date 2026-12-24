fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app-logo.ico");

    #[cfg(target_os = "windows")]
    {
        use std::path::{Path, PathBuf};
        use std::process::Command;

        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
        let res_path = out_dir.join("app.res");

        if let Some(rc_exe) = find_windows_rc_exe() {
            let status = Command::new(&rc_exe)
                .args([
                    "/nologo",
                    "/fo",
                    res_path.to_str().expect("res path"),
                    "assets/app.rc",
                ])
                .status()
                .expect("failed to execute rc.exe");
            assert!(status.success(), "rc.exe failed to compile assets/app.rc");
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        } else {
            println!(
                "cargo:warning=Windows SDK rc.exe not found; executable icon resource skipped"
            );
        }

        fn find_windows_rc_exe() -> Option<PathBuf> {
            // 1. Respect explicit RC_EXE override if provided.
            if let Ok(explicit) = std::env::var("RC_EXE") {
                let p = PathBuf::from(explicit);
                if p.exists() {
                    return Some(p);
                }
            }

            // 2. Scan standard Windows Kits 10 bin directory and pick the newest SDK version.
            let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
            if let Ok(entries) = std::fs::read_dir(kits_bin) {
                let mut candidates: Vec<(Vec<u32>, PathBuf)> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let parts: Vec<u32> = name
                            .split('.')
                            .filter_map(|s| s.parse::<u32>().ok())
                            .collect();
                        if parts.is_empty() {
                            return None;
                        }
                        let x64 = entry.path().join("x64").join("rc.exe");
                        if x64.exists() {
                            return Some((parts, x64));
                        }
                        let x86 = entry.path().join("x86").join("rc.exe");
                        if x86.exists() {
                            return Some((parts, x86));
                        }
                        None
                    })
                    .collect();

                candidates.sort_by(|a, b| b.0.cmp(&a.0));
                if let Some((_, path)) = candidates.into_iter().next() {
                    return Some(path);
                }
            }

            // 3. Fallback to rc.exe on PATH.
            Command::new("where")
                .arg("rc.exe")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .next()
                        .map(|line| PathBuf::from(line.trim()))
                })
                .filter(|p| p.exists())
        }
    }
}
