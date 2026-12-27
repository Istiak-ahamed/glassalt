use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    #[cfg(target_env = "msvc")]
    {
        let manifest = Path::new("glassalt.manifest")
            .canonicalize()
            .expect("glassalt.manifest must exist");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        println!("cargo:rerun-if-changed=glassalt.manifest");

        let icon = Path::new("assets/icon.ico");
        println!("cargo:rerun-if-changed=assets/icon.ico");
        if icon.exists()
            && let Some(rc_exe) = find_rc_exe()
            && let Ok(out_dir) = std::env::var("OUT_DIR")
        {
            let icon_abs = icon.canonicalize().expect("assets/icon.ico canonical path");
            let rc_path = Path::new(&out_dir).join("glassalt_icon.rc");
            let res_path = Path::new(&out_dir).join("glassalt_icon.res");
            let icon_escaped = icon_abs.display().to_string().replace('\\', "\\\\");
            let rc_body = format!("1 ICON \"{icon_escaped}\"\r\n");
            if std::fs::write(&rc_path, rc_body).is_ok() {
                let status = Command::new(rc_exe)
                    .arg("/nologo")
                    .arg(format!("/fo{}", res_path.display()))
                    .arg(&rc_path)
                    .status();
                if status.is_ok_and(|s| s.success()) && res_path.exists() {
                    println!("cargo:rustc-link-arg-bins={}", res_path.display());
                }
            }
        }
    }
}

#[cfg(target_env = "msvc")]
fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(output) = Command::new("where.exe").arg("rc.exe").output()
        && output.status.success()
        && let Ok(stdout) = String::from_utf8(output.stdout)
        && let Some(first) = stdout.lines().next()
    {
        let p = PathBuf::from(first.trim());
        if p.exists() {
            return Some(p);
        }
    }

    let kits_root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(kits_root) {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.exists())
            .collect();
        versions.sort();
        return versions.pop();
    }
    None
}
