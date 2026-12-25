//! The signed index is the commit point. Entries are installed only from a freshly
//! verified archive, never from a network path supplied by a catalog entry.
use super::{Catalog, CatalogPlugin};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::signature;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const BASE: &str = "https://kivio-desktop.xyz/plugin-market/v1";
const MIRROR: &str = "https://raw.githubusercontent.com/kivio-app/kivio-plugins/registry/v1";
const PUBLIC_KEY: &str = "OUPKRKJ71c6Yo9PUjM51c/nsdepReoWp3jThbmC5p6A=";
const INDEX_LIMIT: usize = 16 * 1024;
const ARCHIVE_LIMIT: usize = 32 * 1024 * 1024;

#[derive(Deserialize)]
struct Envelope {
    payload: String,
    signature: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Release {
    schema_version: u32,
    sequence: u64,
    commit: String,
    published_at: String,
    sha256: String,
    size: usize,
}

// The v1 registry publishes stable X.Y.Z versions only.
pub(super) fn version(value: &str) -> Result<[u32; 3], String> {
    let invalid = || format!("无效的市场版本：{value}");
    let mut parts = value.split('.');
    let mut result = [0; 3];
    for number in &mut result {
        let part = parts.next().ok_or_else(invalid)?;
        if !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return Err(invalid());
        }
        *number = part.parse().map_err(|_| invalid())?;
    }
    if parts.next().is_some() {
        return Err(invalid());
    }
    Ok(result)
}

pub(super) fn validate_entry(plugin: &CatalogPlugin) -> Result<(), String> {
    let release = plugin.version.as_deref().ok_or("市场缺少版本")?;
    version(release)?;
    version(
        plugin
            .min_host_version
            .as_deref()
            .ok_or("市场缺少最低宿主版本")?,
    )?;
    match plugin.channel.as_deref() {
        Some("official") => {}
        Some("community") if plugin.official.is_none() && plugin.bundled.is_some() => {}
        _ => return Err(format!("插件来源或安装方式无效：{}", plugin.id)),
    }
    if plugin.icon != format!("icons/{}.png", plugin.id)
        && plugin.icon != format!("icons/{}.svg", plugin.id)
    {
        return Err(format!("插件图标路径无效：{}", plugin.id));
    }
    if plugin.bundled.is_some() {
        if plugin.revision != release {
            return Err(format!("插件版本与 revision 不一致：{}", plugin.id));
        }
    } else if !matches!(plugin.id.as_str(), "feishu-cli" | "wecom-cli")
        || release != "1.0.0"
        || plugin.skill_id != plugin.id
        || !plugin.skills.is_empty()
        || !plugin.required_files.is_empty()
        || plugin.command.is_some()
        || plugin.preset_plugin_id.is_some()
        || plugin.setup != format!("{}-setup/SKILL.md", plugin.id)
        || plugin.entry.as_ref() != Some(&format!("{}/SKILL.md", plugin.id))
        || plugin.unpack != "skills"
    {
        return Err("在线市场不接受新增旧版插件".into());
    }
    Ok(())
}

impl Release {
    pub(super) fn source(&self, id: &str) -> String {
        format!(
            "https://github.com/kivio-app/kivio-plugins/tree/{}/plugins/bundled/{id}",
            self.commit
        )
    }

    fn verify(bytes: &[u8], key: &str) -> Result<Self, String> {
        if bytes.len() > INDEX_LIMIT {
            return Err("市场索引过大".into());
        }
        let envelope: Envelope = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let decode = |data: &str| STANDARD.decode(data).map_err(|e| e.to_string());
        let payload = decode(&envelope.payload)?;
        signature::UnparsedPublicKey::new(&signature::ED25519, decode(key)?)
            .verify(&payload, &decode(&envelope.signature)?)
            .map_err(|_| "市场签名验证失败")?;
        let release: Self = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
        let is_hex = |s: &str, n| {
            s.len() == n
                && s.bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        };
        if release.schema_version != 1
            || release.sequence == 0
            || !is_hex(&release.sha256, 64)
            || !is_hex(&release.commit, 40)
            || !(1..=ARCHIVE_LIMIT).contains(&release.size)
            || chrono::DateTime::parse_from_rfc3339(&release.published_at).is_err()
        {
            return Err("在线市场索引无效".into());
        }
        Ok(release)
    }

    fn check_sequence(&self, old: &Self) -> Result<(), String> {
        if self.sequence < old.sequence || (self.sequence == old.sequence && self != old) {
            return Err("市场发布序号回退或冲突，已保留原目录".into());
        }
        Ok(())
    }

    fn path(&self, root: &Path) -> PathBuf {
        root.join("archives").join(format!("{}.zip", self.sha256))
    }

    fn check_digest(&self, archive: &[u8]) -> Result<(), String> {
        if archive.len() != self.size || format!("{:x}", Sha256::digest(archive)) != self.sha256 {
            return Err("插件市场压缩包完整性校验失败".into());
        }
        Ok(())
    }

    pub(super) fn extract(&self, root: &Path) -> Result<tempfile::TempDir, String> {
        let bytes = read_limited(&self.path(root), self.size)?;
        self.check_digest(&bytes)?;
        unpack(&bytes)
    }
}

fn read_limited(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(max as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("无法读取插件市场缓存：{e}"))?;
    Ok(bytes)
}

fn unpack(archive: &[u8]) -> Result<tempfile::TempDir, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(|e| e.to_string())?;
    if zip.len() > 8192 {
        return Err("市场文件数量过多".into());
    }
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut remaining = 100u64 * 1024 * 1024;
    let mut names = std::collections::HashSet::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?;
        let size = entry.size();
        if !entry.is_file()
            || entry.is_symlink()
            || entry
                .unix_mode()
                .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000))
            || name.len() > 240
            || !name.split('/').all(valid_segment)
            || !names.insert(name.to_lowercase())
            || size > 8 * 1024 * 1024
            || size > remaining
        {
            return Err("市场压缩包包含不安全路径或超限文件".into());
        }
        remaining -= size;
        let path = tmp.path().join(name.as_ref());
        fs::create_dir_all(path.parent().ok_or("市场路径无效")?).map_err(|e| e.to_string())?;
        let mut output = fs::File::create_new(&path).map_err(|e| e.to_string())?;
        let written =
            std::io::copy(&mut entry.take(size + 1), &mut output).map_err(|e| e.to_string())?;
        if written != size {
            return Err("市场文件长度不符".into());
        }
    }
    Ok(tmp)
}

// Apply the same portable path restrictions as the public registry's build script.
fn valid_segment(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with('.')
        || !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return false;
    }
    let lower = part.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or_default();
    !matches!(stem, "con" | "prn" | "aux" | "nul")
        && !matches!(
            lower.as_str(),
            ".git" | ".env" | ".ds_store" | ".npmrc" | "node_modules"
        )
        && !matches!(
            stem.as_bytes(),
            [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
        )
}

// Holding metadata, not an extracted directory, keeps routine local snapshots cheap.
static CURRENT: Mutex<Option<Arc<Catalog>>> = Mutex::new(None);

fn read_index(root: &Path) -> Result<Option<Release>, String> {
    let path = root.join("index.json");
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(None);
    }
    Release::verify(&read_limited(&path, INDEX_LIMIT)?, PUBLIC_KEY).map(Some)
}

pub(super) fn cached(root: &Path) -> Result<Option<Arc<Catalog>>, String> {
    let mut current = CURRENT.lock().map_err(|e| e.to_string())?;
    let Some(release) = read_index(root)? else {
        return Ok(None);
    };
    if let Some(catalog) = current
        .as_ref()
        .filter(|c| c.registry.as_ref() == Some(&release))
    {
        return Ok(Some(catalog.clone()));
    }
    let stage = release.extract(root)?;
    let catalog = Arc::new(super::load_catalog(stage.path(), Some(release))?);
    *current = Some(catalog.clone());
    Ok(Some(catalog))
}

pub(super) struct Update {
    signed_index: Vec<u8>,
    release: Release,
    archive: Vec<u8>,
}

// Fail over on transport failures only. A bad signature, conflicting sequence
// or digest mismatch is never a reason to accept another release silently.
async fn fetch(path: &str, limit: usize) -> Result<Vec<u8>, String> {
    let url = format!("{BASE}/{path}");
    let primary = super::download(&url, limit);
    if let Ok(Ok(bytes)) = tokio::time::timeout(std::time::Duration::from_secs(12), primary).await {
        return Ok(bytes);
    }
    super::download(&format!("{MIRROR}/{path}"), limit).await
}

pub(super) async fn download_release() -> Result<Update, String> {
    let signed_index = fetch("index.json", INDEX_LIMIT).await?;
    let release = Release::verify(&signed_index, PUBLIC_KEY)?;
    let path = format!("archives/{}.zip", release.sha256);
    let archive = match read_limited(&release.path(&super::root()?), release.size) {
        Ok(bytes) if release.check_digest(&bytes).is_ok() => bytes,
        _ => fetch(&path, release.size).await?,
    };
    Ok(Update {
        signed_index,
        release,
        archive,
    })
}

impl Update {
    pub(super) fn publish(self, root: &Path) -> Result<Arc<Catalog>, String> {
        use kivio_chat_core::storage::atomic_write_bytes;
        let previous = read_index(root)?;
        if let Some(old) = &previous {
            self.release.check_sequence(old)?;
        }
        self.release.check_digest(&self.archive)?;
        let stage = unpack(&self.archive)?;
        let catalog = Arc::new(super::load_catalog(
            stage.path(),
            Some(self.release.clone()),
        )?);
        let mut current = CURRENT.lock().map_err(|e| e.to_string())?;
        atomic_write_bytes(&self.release.path(root), &self.archive, "market archive")?;
        atomic_write_bytes(&root.join("index.json"), &self.signed_index, "market index")?;
        *current = Some(catalog.clone());
        if let Some(old) = previous.filter(|old| old.sha256 != self.release.sha256) {
            let _ = fs::remove_file(old.path(root));
        }
        Ok(catalog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market;
    use crate::plugins::packages;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;
    use std::io::Write;

    fn archive(names: &[&str]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for &name in names {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"content").unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn verified_envelope_binds_digest_sequence_and_size() {
        let key = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
        let public = STANDARD.encode(key.public_key().as_ref());
        let bytes = archive(&["catalog.json"]);
        let payload = serde_json::to_vec(&json!({
            "schemaVersion": 1, "sequence": 3, "commit": "a".repeat(40),
            "size": bytes.len(), "sha256": format!("{:x}", Sha256::digest(&bytes)),
            "publishedAt": "2026-12-14T00:00:00Z",
        }))
        .unwrap();
        let signed = serde_json::to_vec(&json!({
            "payload": STANDARD.encode(&payload),
            "signature": STANDARD.encode(key.sign(&payload).as_ref()),
        }))
        .unwrap();
        assert!(Release::verify(&signed, PUBLIC_KEY).is_err());
        let release = Release::verify(&signed, &public).unwrap();
        release.check_digest(&bytes).unwrap();
        let mut altered = bytes.clone();
        altered[0] ^= 1;
        assert!(release.check_digest(&altered).is_err());
        assert!(release.check_digest(&bytes[1..]).is_err());
        let mut other = release.clone();
        other.sequence -= 1;
        assert!(other.check_sequence(&release).is_err());
        other.sequence += 1;
        other.commit = "b".repeat(40);
        assert!(other.check_sequence(&release).is_err());
        other.sequence += 1;
        other.check_sequence(&release).unwrap();
    }

    #[test]
    fn archive_paths_are_portable_and_cannot_escape() {
        let ok = unpack(&archive(&[
            "catalog.json",
            "bundled/demo/.kivio-plugin/plugin.json",
        ]))
        .unwrap();
        assert!(ok.path().join("catalog.json").is_file());
        for name in [
            "../escape",
            "root/../file",
            "C:/file",
            "root\\file",
            "/abs",
            "a./b",
            "aux.txt",
            "a/COM1.txt",
        ] {
            assert!(unpack(&archive(&[name])).is_err(), "{name}");
        }
        assert!(unpack(&archive(&["case", "Case"])).is_err());
    }

    #[test]
    fn stable_versions_compare_numerically() {
        assert!(version("4.10.0").unwrap() > version("4.9.10").unwrap());
        for invalid in ["", "1.2", "1.2.3.4", "+1.0.0", "01.2.3", "1.2.3-beta"] {
            assert!(version(invalid).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "KIVIO_MARKET_TEST_DIR must point to a signed release and its archives"]
    async fn verify_production_release() {
        let root = PathBuf::from(std::env::var_os("KIVIO_MARKET_TEST_DIR").unwrap());
        let release = read_index(&root).unwrap().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let retry = || Update {
            signed_index: fs::read(root.join("index.json")).unwrap(),
            archive: fs::read(release.path(&root)).unwrap(),
            release: release.clone(),
        };
        retry().publish(cache.path()).unwrap();
        fs::write(release.path(cache.path()), b"corrupt").unwrap();
        assert!(release.extract(cache.path()).is_err());
        retry().publish(cache.path()).unwrap();
        fs::remove_file(release.path(cache.path())).unwrap();
        retry().publish(cache.path()).unwrap();
        assert_eq!(read_index(cache.path()).unwrap().as_ref(), Some(&release));
        let stage = release.extract(cache.path()).unwrap();
        let catalog = market::load_catalog(stage.path(), Some(release.clone())).unwrap();
        let installed = tempfile::tempdir().unwrap();
        let _scope = packages::TestPackagesRoot::new(installed.path());
        let mut checked = 0;
        for plugin in catalog
            .plugins
            .iter()
            .filter(|p| p.bundled.is_some() && p.official.is_none() && p.compatible)
        {
            let package = packages::import_catalog_package(
                plugin.bundled.as_ref().unwrap(),
                plugin.registry_source.clone(),
                |_, _| async { Ok(()) },
            )
            .await
            .unwrap();
            assert!(market::bundled_complete(plugin, &package), "{}", plugin.id);
            assert_eq!(package.source, release.source(&plugin.id));
            checked += 1;
        }
        assert!(checked > 0);
        eprintln!(
            "Verified signed sequence {}, {} listings, imported {} standalone packages",
            release.sequence,
            catalog.plugins.len(),
            checked
        );
    }
}
