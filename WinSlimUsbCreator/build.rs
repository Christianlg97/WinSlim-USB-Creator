use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn main() {
    slint_build::compile_with_config(
        "ui/main.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent-dark".into()),
    )
    .unwrap();
    embed_ventoy_theme();
    #[cfg(target_os = "windows")]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icon.ico");
        resource.compile().unwrap();
    }
}

/// Genera `ventoy_theme.rs`: la lista `(ruta relativa, include_bytes!)` de todos
/// los archivos de `assets/ventoy-theme` (salvo `theme.json`, que se fusiona en
/// `ventoy.json`). Así el tema que produce `build-theme.py` se incrusta entero
/// sin mantener una lista a mano.
fn embed_ventoy_theme() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("assets").join("ventoy-theme");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/ventoy-theme");
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();
    assert!(
        files.iter().any(|(name, _)| name.ends_with(".txt")),
        "assets/ventoy-theme no contiene ningún tema; ejecuta ventoy-winslim/theme/build-theme.py"
    );
    let mut code = String::from("&[\n");
    for (name, path) in files {
        code.push_str(&format!(
            "    ({name:?}, include_bytes!({:?}).as_slice()),\n",
            path.display().to_string()
        ));
    }
    code.push_str("]\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("ventoy_theme.rs");
    fs::write(out, code).unwrap();
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, files);
            continue;
        }
        let name = path
            .strip_prefix(root)
            .unwrap()
            .components()
            .map(|part| part.as_os_str().to_str().unwrap())
            .collect::<Vec<_>>()
            .join("/");
        if name != "theme.json" {
            files.push((name, path));
        }
    }
}
