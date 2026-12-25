//! Build-time embedding for a standalone server. Only Vite's public output
//! is eligible. The daemon never reads assets relative to its working directory.
use std::fmt::Write;
use std::io::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};

#[allow(dead_code)]
pub fn generate() {
    let root = Path::new("../dist");
    println!("cargo:rerun-if-changed={}", root.display());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let stats = generate_from(root, &out);
    if !stats.has_frontend {
        println!("cargo:warning=No dist/index.html. The host will serve the API only. Build the frontend first to embed Remote Web.");
    }
    println!(
        "Remote Web assets: {} files, {} bytes packed into {} bytes",
        stats.files, stats.original_bytes, stats.packed_bytes
    );
}

#[allow(dead_code)]
pub struct EmbedStats {
    pub has_frontend: bool,
    pub files: usize,
    pub original_bytes: usize,
    pub packed_bytes: usize,
}

#[allow(dead_code)]
pub fn generate_from(root: &Path, out: &Path) -> EmbedStats {
    let mut files = Vec::new();
    let has_frontend = root.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        && root
            .join("index.html")
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file());
    if has_frontend {
        collect(root, root, &mut files);
    }
    files.sort_unstable();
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
    EmbedStats {
        has_frontend,
        files: files.len(),
        original_bytes: original,
        packed_bytes: offset,
    }
}

#[allow(dead_code)]
pub fn decompress_embedded_asset(
    index: &[(&str, Range<usize>, usize)],
    pack: &[u8],
    relative: &str,
) -> Result<Option<Vec<u8>>, String> {
    let Ok(pos) = index.binary_search_by_key(&relative, |(name, ..)| *name) else {
        return Ok(None);
    };
    let (_, range, size) = &index[pos];
    let bytes = zstd::bulk::decompress(&pack[range.clone()], *size)
        .map_err(|err| format!("decompress embedded asset {relative}: {err}"))?;
    Ok(Some(bytes))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_sorted_pack_excluding_sourcemaps_and_dotfiles_and_decompresses_individually() {
        let dir = tempfile::tempdir().unwrap();
        let dist = dir.path().join("dist");
        let out = dir.path().join("out");
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(dist.join("index.html"), "<html><head></head></html>").unwrap();
        std::fs::write(dist.join("assets/app.js"), "console.log('kivio');").unwrap();
        std::fs::write(dist.join("assets/app.js.map"), "sourcemap").unwrap();
        std::fs::write(dist.join(".DS_Store"), "ignore").unwrap();

        let stats = generate_from(&dist, &out);
        assert!(stats.has_frontend);
        assert_eq!(stats.files, 2);

        let index_src = std::fs::read_to_string(out.join("remote_web_assets.rs")).unwrap();
        assert!(index_src.contains("\"assets/app.js\""));
        assert!(index_src.contains("\"index.html\""));
        assert!(!index_src.contains(".map"));
        assert!(!index_src.contains(".DS_Store"));

        let pack = std::fs::read(out.join("remote_web_assets.bin")).unwrap();
        let compressed_js = zstd::bulk::compress(b"console.log('kivio');", 9).unwrap();
        let index = [("assets/app.js", 0..compressed_js.len(), 21)];
        let decoded = decompress_embedded_asset(&index, &pack, "assets/app.js")
            .unwrap()
            .unwrap();
        assert_eq!(decoded, b"console.log('kivio');");
        assert!(decompress_embedded_asset(&index, &pack, "missing.js")
            .unwrap()
            .is_none());
    }
}
