fn main() {
    #[cfg(target_env = "msvc")]
    {
        let manifest = std::path::Path::new("glassalt.manifest")
            .canonicalize()
            .expect("glassalt.manifest must exist");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        println!("cargo:rerun-if-changed=glassalt.manifest");
    }
}
