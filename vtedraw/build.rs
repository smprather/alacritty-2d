use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let vte = env::var_os("VTEDRAW_VTE_DIR").map_or_else(|| manifest.join("vte"), PathBuf::from);
    println!("cargo:rerun-if-env-changed=VTEDRAW_VTE_DIR");
    for dir in [&vte, &manifest.join("shim"), &manifest.join("src"), &manifest.join("include")] {
        println!("cargo:rerun-if-changed={}", dir.display());
    }

    let version = fs::read_to_string(vte.join("VERSION")).unwrap_or_else(|e| {
        panic!("{}: {e}; run vtedraw/import-vte <vte tree>", vte.join("VERSION").display())
    });
    let version: String =
        version.trim().chars().filter(|c| !matches!(c, '"' | '\\' | '\n')).collect();

    // Every .cc of the vendored directory, so added files need no change here.
    let mut sources: Vec<PathBuf> = fs::read_dir(&vte)
        .expect("vendored VTE directory")
        .map(|entry| entry.expect("vendored VTE directory").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "cc"))
        .collect();
    sources.sort();

    let libs =
        ["cairo", "fontconfig", "pango", "pangocairo", "pangoft2", "glib-2.0", "gobject-2.0"];
    let probe = |metadata: bool| -> Vec<pkg_config::Library> {
        libs.iter()
            .map(|lib| {
                pkg_config::Config::new()
                    .cargo_metadata(metadata)
                    .probe(lib)
                    .unwrap_or_else(|e| panic!("pkg-config {lib}: {e}"))
            })
            .collect()
    };

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("gnu++23")
        // Drawing is the hot path; unoptimised it is unusable even for debugging.
        .opt_level(2)
        .warnings(false)
        .define("VTE_COMPILATION", None)
        .define("VTD_VTE_VERSION", format!("\"{version}\"").as_str())
        // The vendored directory first: its quote includes resolve there anyway.
        .include(&vte)
        .include(manifest.join("shim"))
        .include(manifest.join("include"))
        .files(sources)
        .file(manifest.join("shim/shim.cc"))
        .file(manifest.join("src/batch.cc"))
        .file(manifest.join("src/fontmap.cc"))
        .file(manifest.join("src/vtedraw.cc"));
    for library in probe(false) {
        for path in library.include_paths.iter().filter(|p| p.as_os_str() != "/usr/include") {
            build.flag("-isystem").flag(path.to_str().expect("include path"));
        }
    }
    build.compile("vtedraw_cc");

    // After our archive, so the linker sees the references first.
    probe(true);
}
