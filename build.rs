// Embeds the resources: res/app.rc (Windows manifest: per-monitor DPI v2, long
// paths; the app icon) and a version resource made from Cargo.toml, so
// Explorer's Details tab and installers see a name and version. The Store copy
// gets the same, with a manifest that names no other package. Both are put
// together in one .rc in OUT_DIR.
fn main() {
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    println!("cargo:rerun-if-changed=res/deskmate.ico");
    println!("cargo:rerun-if-changed=res/notes.ico");
    println!("cargo:rerun-if-changed=res/todo.ico");
    // The version comes from here.
    println!("cargo:rerun-if-changed=Cargo.toml");
    // Its DLLs come from System32 only: the setup runs in the downloads
    // folder, where anyone's DLL may lie, and asks for an administrator.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    embed_resource::compile(resources(std::env::var_os("CARGO_FEATURE_STORE").is_some()), embed_resource::NONE).manifest_required().expect("failed to compile the resources");
}

/// The .rc to compile: res/app.rc and what it names, copied to OUT_DIR (rc.exe
/// looks for them next to the .rc), with the version resource added.
fn resources(store: bool) -> std::path::PathBuf {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let manifest = std::fs::read_to_string("res/app.manifest").expect("app.manifest");
    let manifest = if store {
        // The Store's package gives the app its identity.
        let kept: Vec<&str> = manifest.lines().filter(|l| !l.trim_start().starts_with("<msix ")).collect();
        assert_eq!(kept.len() + 1, manifest.lines().count(), "one <msix> line");
        kept.join("\n")
    } else {
        manifest
    };
    std::fs::write(out.join("app.manifest"), manifest).expect("app.manifest");
    std::fs::copy("res/deskmate.ico", out.join("deskmate.ico")).expect("deskmate.ico");
    std::fs::copy("res/notes.ico", out.join("notes.ico")).expect("notes.ico");
    std::fs::copy("res/todo.ico", out.join("todo.ico")).expect("todo.ico");
    let rc = std::fs::read_to_string("res/app.rc").expect("app.rc") + &version_info();
    std::fs::write(out.join("app.rc"), rc).expect("app.rc");
    out.join("app.rc")
}

/// The version resource, from Cargo.toml. 040904b0 is US English, Unicode.
fn version_info() -> String {
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k}"));
    let number = |k: &str| env(k).parse::<u16>().unwrap_or_else(|_| panic!("{k} is a number"));
    let (major, minor, patch) = (number("CARGO_PKG_VERSION_MAJOR"), number("CARGO_PKG_VERSION_MINOR"), number("CARGO_PKG_VERSION_PATCH"));
    let version = format!("{major},{minor},{patch},0");
    let authors = env("CARGO_PKG_AUTHORS").split(':').collect::<Vec<_>>().join(", ");
    // In an .rc string a quote is written twice and a backslash is an escape.
    let text = |s: String| s.replace('\\', "\\\\").replace('"', "\"\"");
    let value = |name: &str, s: String| format!("            VALUE \"{name}\", \"{}\"\n", text(s));
    let mut rc = String::from("#pragma code_page(65001)\n");
    rc.push_str(&format!("1 VERSIONINFO\nFILEVERSION {version}\nPRODUCTVERSION {version}\n"));
    // Same flags and kind as the SDK's winver.h: Windows NT, an application.
    rc.push_str("FILEFLAGSMASK 0x3f\nFILEFLAGS 0\nFILEOS 0x40004\nFILETYPE 1\nFILESUBTYPE 0\n{\n");
    rc.push_str("    BLOCK \"StringFileInfo\"\n    {\n        BLOCK \"040904b0\"\n        {\n");
    rc.push_str(&value("CompanyName", authors.clone()));
    rc.push_str(&value("FileDescription", env("CARGO_PKG_DESCRIPTION")));
    rc.push_str(&value("FileVersion", version.replace(',', ".")));
    rc.push_str(&value("InternalName", "deskmate".into()));
    rc.push_str(&value("LegalCopyright", format!("Copyright (c) {authors}. MIT licence.")));
    rc.push_str(&value("OriginalFilename", "deskmate.exe".into()));
    rc.push_str(&value("ProductName", "Deskmate".into()));
    rc.push_str(&value("ProductVersion", env("CARGO_PKG_VERSION")));
    rc.push_str("        }\n    }\n    BLOCK \"VarFileInfo\"\n    {\n        VALUE \"Translation\", 0x0409, 0x04b0\n    }\n}\n");
    rc
}
