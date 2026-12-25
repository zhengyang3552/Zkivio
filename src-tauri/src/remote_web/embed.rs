//! Build-time embedding for a standalone server. Only Vite's public output
//! is eligible. The daemon never reads assets relative to its working directory.
use std::fmt::Write;
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub fn generate() {
    let root = Path::new("../dist");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut files = Vec::new();
    if root.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        && root
            .join("index.html")
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
    {
        collect(root, root, &mut files);
    } else {
        println!("cargo:warning=No dist/index.html. The host will serve the API only. Build the frontend first to embed Remote Web.");
    }
    files.sort_unstable();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut pack = std::fs::File::create(out.join("remote_web_assets.bin"))
        .expect("create Remote Web resource pack");
    // Each entry is a separate frame. Fetching one file must not decompress
    // the other modules, fonts, PDF engine or images into memory.
    let mut compressor = zstd::bulk::Compressor::new(9).expect("initialize asset compression");
    let (mut original, mut offset) = (0usize, 0usize);
    let mut source = String::from("&[\n");
    for name in &files {
        let bytes = std::fs::read(root.join(name)).expect("read Remote Web asset");
        let compressed = compressor
            .compress(&bytes)
            .expect("compress Remote Web asset");
        pack.write_all(&compressed).expect("pack Remote Web asset");
        let end = offset + compressed.len();
        writeln!(source, "({name:?}, {offset}..{end}, {}),", bytes.len()).unwrap();
        offset = end;
        original += bytes.len();
    }
    source.push_str("]\n");
    std::fs::write(out.join("remote_web_assets.rs"), source).expect("write Remote Web asset index");
    println!(
        "Remote Web assets: {} files, {original} bytes packed into {offset} bytes",
        files.len()
    );
}

fn collect(root: &Path, dir: &Path, names: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read Remote Web dist") {
        let entry = entry.expect("read Remote Web asset");
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let kind = entry.file_type().expect("read Remote Web asset type");
        if kind.is_dir() {
            collect(root, &path, names);
        } else if kind.is_file() && path.extension().is_none_or(|ext| ext != "map") {
            let key = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .expect("UTF-8 asset name");
            names.push(key.replace('\\', "/"));
        }
    }
}
