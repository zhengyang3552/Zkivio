use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

mod merge;

const BOT_DIRECTORY: &str = "bots";
const BOT_DATABASE: &str = "bots.sqlite";
const DIRECTORY_VERSIONS: [(&str, u64); 8] = [
    ("conversations", 1),
    ("external-agent-sessions", 1),
    ("subagents", 1),
    ("artifacts", 1),
    (crate::notes::DIRECTORY, 2),
    (crate::chat::memory::DIRECTORY, 3),
    (crate::chat::knowledge_base::DIRECTORY, 4),
    (BOT_DIRECTORY, 5),
];
pub(crate) const FORMAT: &str = "kivio-chat-backup";
const VERSION: u64 = 5;
pub(super) const MAX_BYTES: u64 = 50 * 1024 * 1024 * 1024;

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn sibling(root: &Path, suffix: &str) -> PathBuf {
    root.with_file_name(format!(
        "{}.{suffix}",
        root.file_name().unwrap_or_default().to_string_lossy()
    ))
}
fn stage_path(root: &Path) -> PathBuf {
    sibling(root, "chat-restore")
}

fn is_backup_sidecar(relative: &Path) -> bool {
    let name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let primary_sidecar = ["-journal", "-shm", "-wal"]
        .iter()
        .filter_map(|suffix| name.strip_suffix(suffix))
        .any(|db| {
            relative.parent() == Some(Path::new("conversations"))
                && crate::chat::history_projection::conversation_db::is_primary(Path::new(db))
        });
    primary_sidecar
        || crate::chat::history_projection::is_archive_sidecar(relative)
        || crate::chat::knowledge_base::is_backup_sidecar(relative)
        || (relative.parent() == Some(Path::new(BOT_DIRECTORY))
            && relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    ["bots.sqlite-wal", "bots.sqlite-shm", "bots.sqlite-journal"]
                        .iter()
                        .any(|sidecar| name.eq_ignore_ascii_case(sidecar))
                }))
}

fn open_bot_database(path: &Path) -> Result<rusqlite::Connection, String> {
    if !path.symlink_metadata().map_err(error)?.is_file() {
        return Err("Bot 备份需要常规数据库文件".into());
    }
    kivio_host_core::sqlite::open_owned_readonly_nofollow(
        path,
        kivio_host_core::sqlite::DEFAULT_BUSY_TIMEOUT,
    )
    .map_err(|err| format!("无法读取 Bot 数据库：{err}"))
}

pub(crate) fn export(root: &Path, destination: &Path) -> Result<(), String> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(error)?;
    let mut zip = zip::ZipWriter::new(temporary.as_file_mut());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("manifest.json", options).map_err(error)?;
    serde_json::to_writer(
        &mut zip,
        &serde_json::json!({"type": FORMAT, "version": VERSION, "sourceRoot": root,
            "appVersion": option_env!("CARGO_PKG_VERSION").unwrap_or("development"),
            "createdAt": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(error)?.as_secs()}),
    )
    .map_err(error)?;
    fn append(
        zip: &mut zip::ZipWriter<&mut fs::File>,
        root: &Path,
        path: &Path,
        remaining: &mut u64,
    ) -> Result<(), String> {
        let relative = path.strip_prefix(root).map_err(error)?;
        if is_backup_sidecar(relative) {
            return Ok(());
        }
        let metadata = fs::symlink_metadata(path).map_err(error)?;
        if metadata.file_type().is_symlink() {
            return Err(format!("不能备份符号链接：{}", path.display()));
        }
        if metadata.is_dir() {
            if relative.starts_with(BOT_DIRECTORY) && relative != Path::new(BOT_DIRECTORY) {
                let name = relative
                    .to_str()
                    .ok_or("备份路径不是 UTF-8")?
                    .replace('\\', "/");
                zip.add_directory(name, zip::write::SimpleFileOptions::default())
                    .map_err(error)?;
            }
            for entry in fs::read_dir(path).map_err(error)? {
                append(zip, root, &entry.map_err(error)?.path(), remaining)?;
            }
        } else if metadata.is_file() {
            let primary = relative.parent() == Some(Path::new("conversations"))
                && crate::chat::history_projection::conversation_db::is_primary(relative);
            let portable = if primary {
                relative.with_extension("json")
            } else {
                relative.to_owned()
            };
            let name = portable
                .to_str()
                .ok_or("备份路径不是 UTF-8")?
                .replace('\\', "/");
            zip.start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .large_file(metadata.len() >= u32::MAX as u64),
            )
            .map_err(error)?;
            let source: Box<dyn Read> = if primary {
                let body = crate::chat::history_projection::conversation_db::read_body(path)
                    .map_err(error)?;
                Box::new(std::io::Cursor::new(body))
            } else {
                Box::new(fs::File::open(path).map_err(error)?)
            };
            let copied = std::io::copy(&mut source.take(*remaining + 1), zip).map_err(error)?;
            *remaining = remaining.checked_sub(copied).ok_or("聊天数据超过 50 GiB")?;
        } else {
            return Err("不支持的聊天文件类型".into());
        }
        Ok(())
    }
    let parent = parent.canonicalize().map_err(error)?;
    let target = parent.join(destination.file_name().ok_or("无效备份路径")?);
    let mut remaining = MAX_BYTES;
    for (directory, _) in DIRECTORY_VERSIONS {
        let _notes = (directory == crate::notes::DIRECTORY).then(crate::notes::lock_storage);
        let _kb = (directory == crate::chat::knowledge_base::DIRECTORY)
            .then(crate::chat::knowledge_base::lock_storage);
        let path = root.join(directory);
        let _memory = (directory == crate::chat::memory::DIRECTORY && root.is_dir())
            .then(|| crate::chat::memory::lock_memory(&path))
            .transpose()?;
        if path.exists() {
            if target.starts_with(path.canonicalize().map_err(error)?) {
                return Err("请将备份保存到聊天数据目录之外".into());
            }
            if directory == crate::chat::knowledge_base::DIRECTORY {
                crate::chat::knowledge_base::checkpoint_for_backup(&path)?;
            }
            let bot_db = path.join(BOT_DATABASE);
            if directory == BOT_DIRECTORY && bot_db.exists() {
                if !path.symlink_metadata().map_err(error)?.is_dir() {
                    return Err("Bot 备份源必须是本机目录".into());
                }
                if !bot_db.symlink_metadata().map_err(error)?.is_file() {
                    return Err("Bot 备份需要常规数据库文件".into());
                }
                let snapshot = tempfile::tempdir_in(&parent).map_err(error)?;
                let snapshot_dir = snapshot.path().join(BOT_DIRECTORY);
                fs::create_dir(&snapshot_dir).map_err(error)?;
                let snapshot_db = snapshot_dir.join(BOT_DATABASE);
                if snapshot_db.to_str().is_none() {
                    return Err("备份路径不是 UTF-8".into());
                }
                kivio_host_core::sqlite::vacuum_into(
                    &bot_db,
                    &snapshot_db,
                    kivio_host_core::sqlite::DEFAULT_BUSY_TIMEOUT,
                )
                .map_err(|err| format!("无法备份 Bot 数据库：{err}"))?;
                append(&mut zip, snapshot.path(), &snapshot_db, &mut remaining)?;
                for entry in fs::read_dir(&path).map_err(error)? {
                    let entry = entry.map_err(error)?;
                    if entry.file_name() != BOT_DATABASE {
                        append(&mut zip, root, &entry.path(), &mut remaining)?;
                    }
                }
            } else {
                append(&mut zip, root, &path, &mut remaining)?;
            }
        }
    }
    zip.finish().map_err(error)?;
    temporary.as_file().sync_all().map_err(error)?;
    temporary.persist(destination).map_err(error)?;
    Ok(())
}

fn strip_source_root<'a>(text: &'a str, source: &str) -> Option<&'a str> {
    let trimmed = source.trim_end_matches(['/', '\\']);
    if let Some(tail) = text.strip_prefix(trimmed) {
        return tail.starts_with(['/', '\\']).then_some(tail);
    }
    let alt = if trimmed.contains('\\') {
        trimmed.replace('\\', "/")
    } else if trimmed.contains('/') {
        trimmed.replace('/', "\\")
    } else {
        return None;
    };
    text.strip_prefix(&alt)
        .filter(|tail| tail.starts_with(['/', '\\']))
}

fn remap(value: &mut serde_json::Value, source: &str, target: &str) {
    match value {
        serde_json::Value::String(text) => {
            if let Some(tail) = strip_source_root(text, source) {
                // Only app-owned resource paths move; project working directories stay unchanged.
                if DIRECTORY_VERSIONS.iter().any(|(dir, _)| {
                    tail.trim_start_matches(['/', '\\'])
                        .starts_with(&format!("{dir}/"))
                        || tail
                            .trim_start_matches(['/', '\\'])
                            .starts_with(&format!("{dir}\\"))
                }) {
                    *text = format!(
                        "{}{}",
                        target.trim_end_matches(['/', '\\']),
                        tail.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR)
                    );
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                remap(item, source, target);
            }
        }
        serde_json::Value::Object(items) => {
            for item in items.values_mut() {
                remap(item, source, target);
            }
        }
        _ => {}
    }
}

pub(crate) fn prepare(root: &Path, archive: &Path) -> Result<(), String> {
    prepare_archive(root, archive, false).map(|_| ())
}

pub(crate) fn prepare_merge(root: &Path, archive: &Path) -> Result<usize, String> {
    prepare_archive(root, archive, true)
}

fn prepare_archive(root: &Path, archive: &Path, merge_chats: bool) -> Result<usize, String> {
    let stage = stage_path(root);
    if stage.exists() {
        return Err("已有待恢复的聊天备份，请先重启应用".into());
    }
    let mut zip = zip::ZipArchive::new(fs::File::open(archive).map_err(error)?).map_err(error)?;
    let manifest: serde_json::Value = serde_json::from_reader(
        zip.by_name("manifest.json")
            .map_err(error)?
            .take(1024 * 1024),
    )
    .map_err(error)?;
    let Some(version) = manifest["version"]
        .as_u64()
        .filter(|version| manifest["type"] == FORMAT && (1..=VERSION).contains(version))
    else {
        return Err("不支持的聊天备份格式或版本".into());
    };
    let source = manifest["sourceRoot"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("备份缺少原始数据路径")?;
    let temporary = tempfile::tempdir_in(root.parent().ok_or("无效数据目录")?).map_err(error)?;
    let data = temporary.path().join("data");
    let directories = DIRECTORY_VERSIONS
        .into_iter()
        .filter_map(|(directory, since)| (version >= since).then_some(directory))
        .collect::<Vec<_>>();
    for directory in directories
        .iter()
        .filter(|&&dir| !merge_chats || dir == "conversations")
    {
        fs::create_dir_all(data.join(directory)).map_err(error)?;
    }
    let mut names = HashSet::new();
    let mut remaining = MAX_BYTES;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(error)?;
        let name = entry.name().map_err(error)?.into_owned();
        if name == "manifest.json" {
            continue;
        }
        let path = Path::new(&name);
        if name.contains(['\\', ':'])
            || name
                .split('/')
                .any(|part| part == "." || part == ".." || part.ends_with(['.', ' ']))
            || !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            || !directories
                .iter()
                .any(|dir| name.starts_with(&format!("{dir}/")))
            || !names.insert(name.to_lowercase())
            || entry
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(format!("无效或重复的备份路径：{name}"));
        }
        if is_backup_sidecar(path) || (merge_chats && !merge::includes(path)) {
            continue;
        }
        let destination = data.join(path);
        if entry.is_dir() {
            fs::create_dir_all(destination).map_err(error)?;
            continue;
        }
        fs::create_dir_all(destination.parent().ok_or("无效路径")?).map_err(error)?;
        let mut file = fs::File::create(&destination).map_err(error)?;
        let copied =
            std::io::copy(&mut (&mut entry).take(remaining + 1), &mut file).map_err(error)?;
        remaining = remaining
            .checked_sub(copied)
            .ok_or("聊天备份解压后超过 50 GiB")?;
        file.sync_all().map_err(error)?;
        drop(file);
        if path.components().count() == 2
            && (name.starts_with("conversations/") || name.starts_with("external-agent-sessions/"))
            && path.extension().is_some_and(|ext| ext == "json")
        {
            let mut value: serde_json::Value =
                serde_json::from_reader(fs::File::open(&destination).map_err(error)?)
                    .map_err(error)?;
            if source != root.to_string_lossy() {
                remap(&mut value, source, &root.to_string_lossy());
                fs::write(&destination, serde_json::to_vec(&value).map_err(error)?)
                    .map_err(error)?;
            }
        }
        if name.starts_with("conversations/")
            && path.components().count() == 2
            && name.ends_with(".draft.jsonl")
            && source != root.to_string_lossy()
        {
            let raw = fs::read_to_string(&destination).map_err(error)?;
            let mut output = String::new();
            for line in raw.lines() {
                if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(line) {
                    remap(&mut value, source, &root.to_string_lossy());
                    output.push_str(&serde_json::to_string(&value).map_err(error)?);
                } else {
                    output.push_str(line);
                }
                output.push('\n');
            }
            fs::write(&destination, output).map_err(error)?;
        }
        fs::OpenOptions::new()
            .write(true)
            .open(&destination)
            .map_err(error)?
            .sync_all()
            .map_err(error)?;
    }
    let bot_db = data.join(BOT_DIRECTORY).join(BOT_DATABASE);
    if bot_db.exists() {
        let db = open_bot_database(&bot_db)?;
        db.prepare("SELECT id, slug FROM bots LIMIT 0")
            .map_err(error)?;
        let check: String = db
            .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
            .map_err(error)?;
        if check != "ok" {
            return Err(format!("Bot 数据库备份损坏：{check}"));
        }
    }
    let count = if merge_chats {
        let selected = temporary.path().join("selected");
        let count = merge::select(root, source, &data.join("conversations"), &selected)?;
        if count == 0 {
            return Ok(0);
        }
        fs::remove_dir_all(data.join("conversations")).map_err(error)?;
        fs::rename(selected, data.join("conversations")).map_err(error)?;
        count
    } else {
        0
    };
    let mode = if merge_chats { merge::MODE } else { FORMAT };
    fs::write(temporary.path().join("ready"), mode).map_err(error)?;
    fs::OpenOptions::new()
        .write(true)
        .open(temporary.path().join("ready"))
        .map_err(error)?
        .sync_all()
        .map_err(error)?;
    fs::rename(temporary.path(), &stage).map_err(error)?;
    let _ = temporary.keep();
    Ok(count)
}

/// Before stores open, resume interrupted directory switches. Previous data is retained.
pub(crate) fn restore_at_startup(root: &Path) -> Result<(), String> {
    let stage = stage_path(root);
    match fs::read_to_string(stage.join("ready")) {
        Ok(mode) if mode == merge::MODE => return merge::install(root, &stage),
        Ok(mode) if mode == FORMAT => {}
        Ok(_) => return Err("无法识别待处理的聊天备份".into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(error(err)),
    }
    let previous = stage.join("previous");
    fs::create_dir_all(&previous).map_err(error)?;
    fs::create_dir_all(root).map_err(error)?;
    for (directory, _) in DIRECTORY_VERSIONS {
        let incoming = stage.join("data").join(directory);
        if !incoming.exists() {
            continue;
        }
        let current = root.join(directory);
        let _memory = (directory == crate::chat::memory::DIRECTORY)
            .then(|| crate::chat::memory::lock_memory(&current))
            .transpose()?;
        let old = previous.join(directory);
        if !old.exists() {
            if current.exists() {
                fs::rename(&current, &old).map_err(error)?;
            } else {
                fs::create_dir(&old).map_err(error)?;
            }
        }
        fs::rename(incoming, current).map_err(error)?;
    }
    if previous.join(BOT_DIRECTORY).is_dir() {
        crate::chat::orchestration_queue::OrchestrationQueue::reconcile_restored_bot_mail(
            root, &previous,
        )?;
    }
    let retained = sibling(
        root,
        &format!("chat-before-restore-{}", uuid::Uuid::new_v4()),
    );
    fs::rename(stage, retained).map_err(error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::memory::{
        memory_dir_at, read_layer_at, save_layer_at, tool_modify_at, MemoryLayer,
    };
    use std::io::Write;

    #[test]
    fn merge_adds_new_chats_and_keeps_both_sides_of_a_diverged_chat() {
        use serde_json::{json, Value};

        let workspace = tempfile::tempdir().unwrap();
        let a = workspace.path().join("computer-a");
        let b = workspace.path().join("computer-b");
        let a_chats = a.join("conversations");
        let b_chats = b.join("conversations");
        let zip = workspace.path().join("from-b.zip");
        let local_shared_dir = a_chats.join("conv_shared_attachments");
        let incoming_shared_dir = b_chats.join("conv_shared_attachments");
        fs::create_dir_all(&local_shared_dir).unwrap();
        fs::create_dir_all(&incoming_shared_dir).unwrap();
        fs::write(local_shared_dir.join("same-name.pdf"), b"original on A").unwrap();
        fs::write(incoming_shared_dir.join("same-name.pdf"), b"original on B").unwrap();

        let chat = |id: &str, messages: Vec<Value>| {
            json!({
                "id": id, "title": id, "model": "model", "provider_id": "provider",
                "created_at": 1, "updated_at": 2, "messages": messages,
            })
        };
        let line = |id: &str, body: &str| {
            json!({
                "id": id, "content": body, "role": "user", "timestamp": 1,
            })
        };
        let common = line("msg_first", "shared history");
        let a_tail = line("msg_a", "only on A");
        let b_tail = line(
            "msg_b",
            &format!(
                "[report]({})",
                incoming_shared_dir.join("same-name.pdf").display()
            ),
        );
        let a_shared = chat("conv_shared", vec![common.clone(), a_tail.clone()]).to_string();
        let live_db = a_chats.join("conv_shared.sqlite3");
        crate::chat::history_projection::conversation_db::write(&live_db, &a_shared).unwrap();
        let write = |dir: &Path, id: &str, messages| {
            fs::write(
                dir.join(format!("{id}.json")),
                chat(id, messages).to_string(),
            )
            .unwrap();
        };
        write(&b_chats, "conv_shared", vec![common.clone(), b_tail]);
        write(&a_chats, "conv_a_only", vec![a_tail.clone()]);
        write(
            &b_chats,
            "conv_b_only",
            vec![line("msg_b_only", "new chat on B")],
        );
        write(&a_chats, "conv_unchanged", vec![common.clone()]);
        write(&b_chats, "conv_unchanged", vec![common.clone()]);
        write(&a_chats, "conv_a_ahead", vec![common.clone(), a_tail]);
        write(&b_chats, "conv_a_ahead", vec![common]);
        fs::write(a_chats.join("projects.json"), b"{\"projects\":[]}").unwrap();
        fs::write(
            b_chats.join("projects.json"),
            b"{\"projects\":[{\"id\":\"proj_b\"}]}",
        )
        .unwrap();
        export(&b, &zip).unwrap();

        assert_eq!(prepare_merge(&a, &zip).unwrap(), 2);
        assert!(!a_chats.join("conv_b_only.json").exists());
        assert!(prepare(&a, &zip).is_err());
        restore_at_startup(&a).unwrap();
        assert_eq!(
            crate::chat::history_projection::conversation_db::read_body(&live_db).unwrap(),
            a_shared,
        );
        assert_eq!(
            fs::read(local_shared_dir.join("same-name.pdf")).unwrap(),
            b"original on A"
        );
        assert_eq!(
            fs::read(a_chats.join("projects.json")).unwrap(),
            b"{\"projects\":[]}"
        );
        assert!(a_chats.join("conv_a_only.json").exists());
        assert!(a_chats.join("conv_b_only.json").exists());

        let copy_id = crate::chat::storage::conversation_file_ids_in_dir(&a_chats)
            .unwrap()
            .into_iter()
            .find(|id| id.starts_with("conv_import_"))
            .unwrap();
        let copy = crate::chat::storage::read_conversation_file(
            &a_chats.join(format!("{copy_id}.json")),
            &copy_id,
        )
        .unwrap();
        let copied_file = a_chats
            .join(format!("{copy_id}_attachments"))
            .join("same-name.pdf");
        assert_eq!(copy.id, copy_id);
        assert_eq!(
            copy.messages
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["msg_first", "msg_b"]
        );
        assert!(copy.messages[1]
            .content
            .contains(&*copied_file.to_string_lossy()));
        assert_eq!(fs::read(copied_file).unwrap(), b"original on B");
        let listed = crate::chat::storage::load_index_or_scan(&a).unwrap();
        assert_eq!(listed.conversations.len(), 6);
        assert!(listed.conversations.iter().any(|row| row.id == copy_id));
        assert!(listed
            .conversations
            .iter()
            .any(|row| row.id == "conv_b_only"));
        assert_eq!(prepare_merge(&a, &zip).unwrap(), 0);
        assert!(!stage_path(&a).exists());
    }

    #[test]
    fn merge_round_trip_heals_existing_index_and_handles_cross_separators() {
        use serde_json::json;

        let workspace = tempfile::tempdir().unwrap();
        let a = workspace.path().join("computer-a");
        let b = workspace.path().join("computer-b");
        let a_chats = a.join("conversations");
        let a_zip = workspace.path().join("from-a.zip");
        let b_zip = workspace.path().join("from-b.zip");
        let artifact_dir = a_chats.join("conv_unchanged_attachments");
        fs::create_dir_all(&artifact_dir).unwrap();
        let artifact_file = artifact_dir.join("chart.png");
        fs::write(&artifact_file, b"png").unwrap();

        let slash_path = artifact_file.to_string_lossy().replace('\\', "/");
        let unchanged = json!({
            "id": "conv_unchanged", "title": "Unchanged", "model": "m", "provider_id": "p",
            "created_at": 1, "updated_at": 2,
            "messages": [{
                "id": "msg_1", "role": "assistant", "content": "chart ready", "timestamp": 1,
                "artifacts": [{ "id": "art_1", "name": "chart.png", "mime_type": "image/png", "data_url": "", "path": slash_path }]
            }],
        });
        let b_ahead_base = json!({
            "id": "conv_b_ahead", "title": "Continued on B", "model": "m", "provider_id": "p",
            "created_at": 1, "updated_at": 2,
            "messages": [{ "id": "msg_base", "role": "user", "content": "start", "timestamp": 1 }],
        });
        let a_only = json!({
            "id": "conv_a_only", "title": "Only on A", "model": "m", "provider_id": "p",
            "created_at": 1, "updated_at": 3,
            "messages": [{ "id": "msg_a", "role": "user", "content": "private on A", "timestamp": 3 }],
        });
        fs::write(a_chats.join("conv_unchanged.json"), unchanged.to_string()).unwrap();
        fs::write(a_chats.join("conv_b_ahead.json"), b_ahead_base.to_string()).unwrap();
        export(&a, &a_zip).unwrap();

        // Restore A -> B, then let A and B diverge independently.
        prepare(&b, &a_zip).unwrap();
        restore_at_startup(&b).unwrap();
        fs::write(a_chats.join("conv_a_only.json"), a_only.to_string()).unwrap();
        // Seed an on-disk index.json on A before merging B back (cold cache simulates restart).
        let seeded_index = crate::chat::types::ConversationIndex {
            conversations: ["conv_unchanged", "conv_b_ahead", "conv_a_only"]
                .into_iter()
                .map(|id| {
                    let chat = crate::chat::storage::read_conversation_file(
                        &a_chats.join(format!("{id}.json")),
                        id,
                    )
                    .unwrap();
                    crate::chat::types::ConversationListItem::from(&chat)
                })
                .collect(),
        };
        fs::write(
            a_chats.join("index.json"),
            serde_json::to_vec(&seeded_index).unwrap(),
        )
        .unwrap();

        let b_chats = b.join("conversations");
        let mut b_ahead = crate::chat::storage::read_conversation_file(
            &b_chats.join("conv_b_ahead.json"),
            "conv_b_ahead",
        )
        .unwrap();
        b_ahead.messages.push(
            serde_json::from_value(json!({
                "id": "msg_b_extra", "role": "user", "content": "follow up on B", "timestamp": 4
            }))
            .unwrap(),
        );
        fs::write(
            b_chats.join("conv_b_ahead.json"),
            serde_json::to_vec(&b_ahead).unwrap(),
        )
        .unwrap();
        fs::write(
            b_chats.join("conv_b_new.json"),
            json!({
                "id": "conv_b_new", "title": "New on B", "model": "m", "provider_id": "p",
                "created_at": 5, "updated_at": 5,
                "messages": [{ "id": "msg_b_new", "role": "user", "content": "fresh on B", "timestamp": 5 }],
            })
            .to_string(),
        )
        .unwrap();
        export(&b, &b_zip).unwrap();

        // Merge B back into A: conv_unchanged must NOT duplicate despite slash/backslash remap.
        assert_eq!(prepare_merge(&a, &b_zip).unwrap(), 2);
        restore_at_startup(&a).unwrap();

        // Cold-start index read must heal existing index.json with the merged conversations.
        let healed_index = crate::chat::storage::load_index_or_scan(&a).unwrap();
        assert!(crate::chat::storage::conversation_index_needs_persist(&a));
        assert_eq!(healed_index.conversations.len(), 5);
        assert!(healed_index
            .conversations
            .iter()
            .any(|c| c.id == "conv_a_only"));
        assert!(healed_index
            .conversations
            .iter()
            .any(|c| c.id == "conv_b_new"));
        assert!(healed_index
            .conversations
            .iter()
            .any(|c| c.id == "conv_b_ahead"));
        assert!(healed_index
            .conversations
            .iter()
            .any(|c| c.id.starts_with("conv_import_") && c.title.ends_with("（备份副本）")));
        assert_eq!(prepare_merge(&a, &b_zip).unwrap(), 0);
    }

    #[test]
    fn merge_resumes_after_moving_attachments_and_cannot_replace_a_live_chat() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let source_chats = source.join("conversations");
        let target_chats = target.join("conversations");
        fs::create_dir_all(source_chats.join("conv_new_attachments")).unwrap();
        fs::write(
            source_chats.join("conv_new_attachments/picture.png"),
            b"image",
        )
        .unwrap();
        fs::write(
            source_chats.join("conv_new.json"),
            br#"{"id":"conv_new","title":"incoming","provider_id":"p","model":"m","created_at":1,"updated_at":2,"messages":[]}"#,
        ).unwrap();
        let zip = workspace.path().join("backup.zip");
        export(&source, &zip).unwrap();
        assert_eq!(prepare_merge(&target, &zip).unwrap(), 1);

        fs::create_dir_all(&target_chats).unwrap();
        let live_chat = target_chats.join("conv_new.json");
        fs::write(&live_chat, b"local chat appeared before restart").unwrap();
        assert!(restore_at_startup(&target).is_err());
        assert_eq!(
            fs::read(&live_chat).unwrap(),
            b"local chat appeared before restart"
        );
        assert!(!target_chats.join("conv_new_attachments").exists());
        fs::remove_file(&live_chat).unwrap();

        fs::rename(
            stage_path(&target).join("data/conversations/conv_new_attachments"),
            target_chats.join("conv_new_attachments"),
        )
        .unwrap();
        restore_at_startup(&target).unwrap();
        assert!(live_chat.exists());
        assert_eq!(
            fs::read(target_chats.join("conv_new_attachments/picture.png")).unwrap(),
            b"image"
        );
        assert!(!stage_path(&target).exists());
    }

    #[test]
    fn full_archive_restores_live_bot_data_and_home_files() {
        crate::host_wiring::install_all_hosts();
        use crate::bots::{
            items::{list_items, save_item, SaveBotItemArgs},
            routing::SendDestination,
            store::{
                direct::{DirectKind, DirectSend, DirectSendRoute, DirectSource},
                BotStore,
            },
            types::BotCreateInput,
        };

        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let store = BotStore::open(source.join("bots")).unwrap();
        let create = |name: &str| {
            store
                .create_bot(BotCreateInput {
                    name: name.into(),
                    ..Default::default()
                })
                .unwrap()
                .0
        };
        let sender = create("Assistant");
        let recipient = create("Researcher");
        store
            .set_home_conversation_id(&sender.id, "conv_sender")
            .unwrap();
        store
            .set_home_conversation_id(&recipient.id, "conv_recipient")
            .unwrap();
        save_item(
            &store,
            &recipient.id,
            "conv_recipient",
            SaveBotItemArgs {
                title: Some("Prepare the report".into()),
                done_means: Some("A verified report".into()),
                conversation_id: Some("conv_recipient".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let message = store
            .direct_send(
                &DirectSource {
                    bot_id: &sender.id,
                    conversation_id: "conv_sender",
                    scope_id: "conv_sender",
                    operation_key: None,
                },
                &DirectSend {
                    target: &recipient.id,
                    subject: "Report",
                    body: "Please check the attachment",
                    kind: DirectKind::Question,
                    destination: SendDestination::Home,
                    causal_message_id: None,
                },
                &DirectSendRoute {
                    to_bot_id: &recipient.id,
                    target_conversation_id: "conv_recipient",
                    item_uid: None,
                },
                |_| Ok("Check the attachment".into()),
            )
            .unwrap();
        let home = store.bot_home_dir(&recipient);
        fs::write(home.join("SOUL.md"), b"Research and verify reports").unwrap();
        fs::write(home.join("MEMORY.md"), b"Remember the weekly report").unwrap();
        fs::create_dir_all(home.join("deliverables/drafts")).unwrap();
        fs::write(home.join("deliverables/report.bin"), [0, 1, 2, 255]).unwrap();
        fs::create_dir_all(source.join("conversations")).unwrap();
        fs::write(
            source.join("conversations/conv_recipient.json"),
            serde_json::to_vec(&serde_json::json!({
                "botId": recipient.id,
                "workingDir": home,
            }))
            .unwrap(),
        )
        .unwrap();

        let archive = workspace.path().join("chat.zip");
        assert!(
            source
                .join("bots/bots.sqlite-wal")
                .metadata()
                .unwrap()
                .len()
                > 0
        );
        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        let restored = BotStore::open(target.join("bots")).unwrap();
        let bot = restored.get_bot(&recipient.id).unwrap();
        let restored_home = restored.bot_home_dir(&bot);
        assert_eq!(bot.home_conversation_id.as_deref(), Some("conv_recipient"));
        assert_eq!(
            restored.read_soul_document(&bot.id).unwrap().content,
            "Research and verify reports"
        );
        assert_eq!(
            restored.read_memory_document(&bot.id).unwrap().content,
            "Remember the weekly report"
        );
        assert_eq!(
            list_items(&restored, &bot.id, false).unwrap()[0].title,
            "Prepare the report"
        );
        assert_eq!(
            restored
                .direct_message(&message.message_id)
                .unwrap()
                .unwrap()
                .body,
            "Please check the attachment"
        );
        assert_eq!(
            fs::read(restored_home.join("deliverables/report.bin")).unwrap(),
            [0, 1, 2, 255]
        );
        assert!(restored_home.join("deliverables/drafts").is_dir());
        let conversation: serde_json::Value = serde_json::from_slice(
            &fs::read(target.join("conversations/conv_recipient.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(conversation["workingDir"], serde_json::json!(restored_home));
    }

    #[test]
    fn full_archive_roundtrips_notes_and_trash_and_preserves_previous_notes() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let note_dir = source.join("notes");
        fs::create_dir_all(note_dir.join(".trash/item")).unwrap();
        fs::create_dir_all(target.join("notes")).unwrap();
        fs::write(note_dir.join("周报.md"), "---\ntags: [work]\n---\n周报正文").unwrap();
        fs::write(note_dir.join("folders.json"), r#"["工作"]"#).unwrap();
        fs::write(note_dir.join(".trash/item/old.md"), b"deleted draft").unwrap();
        fs::write(target.join("notes/previous.md"), b"previous").unwrap();
        let archive = workspace.path().join("full.zip");

        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        for name in ["周报.md", "folders.json", ".trash/item/old.md"] {
            assert_eq!(
                fs::read(target.join("notes").join(name)).unwrap(),
                fs::read(note_dir.join(name)).unwrap()
            );
        }
        assert!(!target.join("notes/previous.md").exists());
        let retained = workspace
            .path()
            .read_dir()
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("target.chat-before-restore-")
            })
            .unwrap();
        assert_eq!(
            fs::read(retained.path().join("previous/notes/previous.md")).unwrap(),
            b"previous"
        );
    }

    #[test]
    fn full_archive_restores_compacted_memory_and_keeps_previous_memory() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let source_memory = memory_dir_at(&source).unwrap();
        let target_memory = memory_dir_at(&target).unwrap();
        let layers = [MemoryLayer::L1, MemoryLayer::L2];
        let old_detail = format!("## 项目细节\n\n{}", "细节".repeat(815));
        let new_preference = "当前偏好".repeat(20);
        save_layer_at(&source_memory, MemoryLayer::L1, &old_detail).unwrap();
        save_layer_at(&source_memory, MemoryLayer::L2, "长期记录").unwrap();
        tool_modify_at(
            &source_memory,
            &serde_json::json!({
                "layer": "l1", "operation": "append", "content": &new_preference,
            }),
        )
        .unwrap();
        for layer in layers {
            save_layer_at(&target_memory, layer, "Previous memory").unwrap();
        }
        let archive = workspace.path().join("chat.zip");

        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        for layer in layers {
            assert_eq!(
                read_layer_at(&target_memory, layer).unwrap().content,
                read_layer_at(&source_memory, layer).unwrap().content
            );
        }
        let online = read_layer_at(&target_memory, MemoryLayer::L1)
            .unwrap()
            .content;
        let long_term = read_layer_at(&target_memory, MemoryLayer::L2)
            .unwrap()
            .content;
        assert!(online.contains(&new_preference));
        assert!(long_term.contains(&old_detail));
        let retained_memory = fs::read_dir(workspace.path())
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("target.chat-before-restore-")
            })
            .unwrap()
            .path()
            .join("previous/chat-memory");
        for layer in layers {
            assert_eq!(
                read_layer_at(&retained_memory, layer).unwrap().content,
                "Previous memory"
            );
        }
    }

    #[test]
    fn full_archive_roundtrips_knowledge_base_flushes_wal_and_preserves_previous() {
        use crate::chat::knowledge_base::{store, DocStatus, KnowledgeChunk, KnowledgeDocument};

        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let scratch = workspace.path().join("scratch");
        let kb_id = "kb_demo";
        let kb_dir = source.join("knowledge_base").join(kb_id);
        fs::create_dir_all(kb_dir.join("sources")).unwrap();
        fs::create_dir_all(target.join("knowledge_base")).unwrap();
        fs::write(
            source.join("knowledge_base/libraries.json"),
            r#"[{"id":"kb_demo","name":"手册","embeddingProviderId":"openai","embeddingModel":"text-embedding-3-small","embeddingDim":2,"createdAt":1,"updatedAt":1,"docCount":1,"chunkCount":1,"embedBatchSize":0}]"#,
        )
        .unwrap();
        fs::write(
            kb_dir.join("sources/doc_1__guide.md"),
            b"# Kivio Guide\nFull backup includes knowledge bases.",
        )
        .unwrap();
        fs::write(target.join("knowledge_base/libraries.json"), b"previous-kb").unwrap();

        // Build a WAL-mode SQLite store whose newly committed document + vector chunk
        // reside only in `store.db-wal` (autocheckpoint disabled), then copy `store.db`
        // and `store.db-wal` to simulate an uncheckpointed WAL on disk before backup.
        let scratch_db = scratch.join("store.db");
        let conn = store::open_db(&scratch_db).unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        let doc = KnowledgeDocument {
            id: "doc_1".into(),
            name: "guide.md".into(),
            size_bytes: 51,
            hash: "abc".into(),
            chunk_count: 1,
            status: DocStatus::Ready,
            error: None,
            created_at: 1,
            source_url: None,
        };
        store::insert_doc(&conn, &doc).unwrap();
        let chunk = KnowledgeChunk {
            id: "chk_1".into(),
            doc_id: "doc_1".into(),
            doc_name: "guide.md".into(),
            text: "全量备份包含知识库与向量索引".into(),
            heading_path: Some("备份".into()),
            page: None,
            char_start: 0,
            char_end: 14,
            order_index: 0,
            embedding: vec![1.0, 0.0],
        };
        store::replace_doc_chunks(&conn, "doc_1", 2, &[chunk]).unwrap();
        let scratch_wal = scratch_db.with_extension("db-wal");
        assert!(
            fs::metadata(&scratch_wal).unwrap().len() > 0,
            "expected committed WAL frames before copying into source"
        );
        fs::copy(&scratch_db, kb_dir.join("store.db")).unwrap();
        fs::copy(&scratch_wal, kb_dir.join("store.db-wal")).unwrap();
        drop(conn);

        let archive = workspace.path().join("full-kb.zip");
        export(&source, &archive).unwrap();

        let mut zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
        assert!(zip.by_name("knowledge_base/libraries.json").is_ok());
        assert!(zip.by_name("knowledge_base/kb_demo/store.db").is_ok());
        assert!(zip
            .by_name("knowledge_base/kb_demo/sources/doc_1__guide.md")
            .is_ok());
        assert!(zip.by_name("knowledge_base/kb_demo/store.db-wal").is_err());
        assert!(zip.by_name("knowledge_base/kb_demo/store.db-shm").is_err());
        drop(zip);

        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();

        assert_eq!(
            fs::read(target.join("knowledge_base/libraries.json")).unwrap(),
            fs::read(source.join("knowledge_base/libraries.json")).unwrap()
        );
        assert_eq!(
            fs::read(target.join("knowledge_base/kb_demo/sources/doc_1__guide.md")).unwrap(),
            b"# Kivio Guide\nFull backup includes knowledge bases."
        );
        let restored_conn =
            store::open_db(&target.join("knowledge_base/kb_demo/store.db")).unwrap();
        let docs = store::load_docs(&restored_conn).unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].id, "doc_1");
        let hits =
            store::hybrid_search(&restored_conn, &[1.0, 0.0], "知识库", 5, 0.7, 0.3).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0.doc_id, "doc_1");

        let retained = workspace
            .path()
            .read_dir()
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("target.chat-before-restore-")
            })
            .unwrap();
        assert_eq!(
            fs::read(
                retained
                    .path()
                    .join("previous/knowledge_base/libraries.json")
            )
            .unwrap(),
            b"previous-kb"
        );
    }

    #[test]
    fn export_rejects_busy_knowledge_base_wal_without_overwriting_archive() {
        use crate::chat::knowledge_base::{store, DocStatus, KnowledgeDocument};

        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let db_path = source.join("knowledge_base/kb_busy/store.db");
        let writer = store::open_db(&db_path).unwrap();
        writer
            .execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        let reader = store::open_db(&db_path).unwrap();
        // Hold an active read transaction so TRUNCATE checkpoint cannot complete.
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))
            .unwrap();
        store::insert_doc(
            &writer,
            &KnowledgeDocument {
                id: "doc_busy".into(),
                name: "busy.md".into(),
                size_bytes: 10,
                hash: "h".into(),
                chunk_count: 0,
                status: DocStatus::Ready,
                error: None,
                created_at: 1,
                source_url: None,
            },
        )
        .unwrap();

        let archive = workspace.path().join("existing.zip");
        fs::write(&archive, b"keep-existing").unwrap();
        let err = export(&source, &archive).unwrap_err();
        assert!(err.contains("busy") || err.contains("占用"), "got: {err}");
        assert_eq!(fs::read(&archive).unwrap(), b"keep-existing");
        drop(reader);
        drop(writer);
    }

    #[test]
    fn older_archives_preserve_data_outside_their_scope() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        fs::create_dir_all(target.join("notes")).unwrap();
        fs::write(target.join("notes/current.md"), b"keep me").unwrap();
        let memory = memory_dir_at(&target).unwrap();
        save_layer_at(&memory, MemoryLayer::L1, "keep memory").unwrap();
        fs::create_dir_all(target.join("knowledge_base")).unwrap();
        fs::write(target.join("knowledge_base/libraries.json"), b"keep kb").unwrap();
        fs::create_dir_all(target.join("bots/existing")).unwrap();
        fs::write(target.join("bots/existing/notes.md"), b"keep Bot files").unwrap();
        let archive = workspace.path().join("old.zip");
        for (version, note, mem) in [
            (1, "keep me", "keep memory"),
            (2, "from version 2", "keep memory"),
            (3, "from version 3", "from version 3 memory"),
            (4, "from version 4", "from version 4 memory"),
        ] {
            let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            write!(
                zip,
                "{}",
                serde_json::json!({"type": FORMAT, "version": version, "sourceRoot": source})
            )
            .unwrap();
            if version >= 2 {
                zip.start_file("notes/current.md", options).unwrap();
                zip.write_all(note.as_bytes()).unwrap();
            }
            if version >= 3 {
                zip.start_file("chat-memory/L1.md", options).unwrap();
                zip.write_all(mem.as_bytes()).unwrap();
            }
            if version >= 4 {
                zip.start_file("knowledge_base/libraries.json", options)
                    .unwrap();
                zip.write_all(b"keep kb").unwrap();
            }
            zip.finish().unwrap();

            prepare(&target, &archive).unwrap();
            restore_at_startup(&target).unwrap();
            assert_eq!(
                fs::read_to_string(target.join("notes/current.md")).unwrap(),
                note
            );
            assert_eq!(
                read_layer_at(&memory, MemoryLayer::L1).unwrap().content,
                mem
            );
            assert_eq!(
                fs::read_to_string(target.join("knowledge_base/libraries.json")).unwrap(),
                "keep kb"
            );
            assert_eq!(
                fs::read(target.join("bots/existing/notes.md")).unwrap(),
                b"keep Bot files"
            );
        }

        let archive = workspace.path().join("current.zip");
        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        assert_eq!(target.join("notes").read_dir().unwrap().count(), 0);
        assert_eq!(memory.read_dir().unwrap().count(), 0);
        assert_eq!(target.join("knowledge_base").read_dir().unwrap().count(), 0);
        assert_eq!(target.join("bots").read_dir().unwrap().count(), 0);
    }
    #[test]
    fn restart_resumes_after_old_directory_was_moved() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        fs::create_dir_all(source.join("conversations")).unwrap();
        fs::write(source.join("conversations/conv_new.json"), b"{}").unwrap();
        let archive = workspace.path().join("chat.zip");
        export(&source, &archive).unwrap();
        let target = workspace.path().join("target.dev");
        fs::create_dir_all(target.join("conversations")).unwrap();
        fs::write(target.join("conversations/conv_old.json"), b"{}").unwrap();
        prepare(&target, &archive).unwrap();
        let stage = stage_path(&target);
        fs::create_dir(stage.join("previous")).unwrap();
        fs::rename(
            target.join("conversations"),
            stage.join("previous/conversations"),
        )
        .unwrap();
        restore_at_startup(&target).unwrap();
        assert!(target.join("conversations/conv_new.json").exists());
        assert!(fs::read_dir(workspace.path())
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("target.dev.chat-before-restore-")
                && entry
                    .path()
                    .join("previous/conversations/conv_old.json")
                    .exists()));
        assert_ne!(
            stage_path(&target),
            stage_path(&workspace.path().join("target.test"))
        );
    }

    #[test]
    fn failed_export_preserves_previous_archive_and_rejects_self_inclusion() {
        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir(workspace.path().join("conversations")).unwrap();
        let path = workspace.path().join("conversations/backup.zip");
        fs::write(&path, b"previous").unwrap();
        assert!(export(workspace.path(), &path).is_err());
        assert_eq!(fs::read(path).unwrap(), b"previous");
    }
    #[test]
    fn sqlite_and_legacy_conversations_share_the_portable_backup_format() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        let archive = temp.path().join("backup.zip");
        let dir = source.join("conversations");
        fs::create_dir_all(&dir).unwrap();
        let document = |id: &str, root: &Path| {
            serde_json::json!({
                "id": id, "title":"test", "provider_id":"p", "model":"m", "created_at":1, "updated_at":2,
                "messages":[{"id":"msg_a","role":"assistant","timestamp":1,"content":"完整回复",
                "api_messages":[{"path":root.join("conversations").join("image.png")}]}]
            })
        };
        fs::write(
            dir.join("conv_old.json"),
            document("conv_old", &source).to_string(),
        )
        .unwrap();
        crate::chat::history_projection::conversation_db::write(
            &dir.join("conv_new.sqlite3"),
            &document("conv_new", &source).to_string(),
        )
        .unwrap();
        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        for id in ["conv_old", "conv_new"] {
            let file =
                fs::File::open(target.join("conversations").join(format!("{id}.json"))).unwrap();
            assert_eq!(
                serde_json::from_reader::<_, serde_json::Value>(file).unwrap(),
                document(id, &target)
            );
        }
    }

    #[test]
    fn round_trip_keeps_project_order_messages_and_binary_attachments() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        fs::create_dir_all(source.join("conversations/conv_one_attachments")).unwrap();
        fs::write(
            source.join("conversations/projects.json"),
            br#"{"projects":[{"id":"b","path":"D:/code/demo"},{"id":"a"}]}"#,
        )
        .unwrap();
        fs::write(source.join("conversations/conv_one.json"), serde_json::to_vec(&serde_json::json!({"projectId":"b","messages":[{"content":"hello","path":source.join("conversations/conv_one_attachments/image.png") }]})).unwrap()).unwrap();
        fs::write(
            source.join("conversations/conv_one_attachments/image.png"),
            [0, 1, 2, 255],
        )
        .unwrap();
        fs::write(
            source.join("conversations/conv_one_attachments/raw.json"),
            b"not parsed: user attachment",
        )
        .unwrap();
        fs::write(source.join("settings.json"), b"private configuration").unwrap();
        let archive = workspace.path().join("chat.zip");
        export(&source, &archive).unwrap();
        let target = workspace.path().join("target");
        fs::create_dir_all(target.join("conversations")).unwrap();
        fs::write(target.join("conversations/old.json"), b"{}").unwrap();
        prepare(&target, &archive).unwrap();
        assert!(target.join("conversations/old.json").exists());
        restore_at_startup(&target).unwrap();
        restore_at_startup(&target).unwrap();
        assert!(!target.join("conversations/old.json").exists());
        assert!(!target.join("settings.json").exists());
        assert_eq!(
            fs::read(target.join("conversations/conv_one_attachments/raw.json")).unwrap(),
            b"not parsed: user attachment"
        );
        assert_eq!(
            fs::read(target.join("conversations/conv_one_attachments/image.png")).unwrap(),
            [0, 1, 2, 255]
        );
        let restored: serde_json::Value =
            serde_json::from_slice(&fs::read(target.join("conversations/conv_one.json")).unwrap())
                .unwrap();
        assert!(restored["messages"][0]["path"]
            .as_str()
            .unwrap()
            .starts_with(&*target.to_string_lossy()));
        assert_eq!(
            fs::read(target.join("conversations/projects.json")).unwrap(),
            fs::read(source.join("conversations/projects.json")).unwrap()
        );
    }
    #[test]
    fn rejects_traversal_without_touching_live_data() {
        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("bad.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", options).unwrap();
        zip.write_all(br#"{"type":"kivio-chat-backup","version":1,"sourceRoot":"/old"}"#)
            .unwrap();
        zip.start_file("conversations/../../escape", options)
            .unwrap();
        zip.write_all(b"no").unwrap();
        zip.finish().unwrap();
        let root = workspace.path().join("target");
        assert!(prepare(&root, &path).is_err());
        assert!(prepare_merge(&root, &path).is_err());
        assert!(!root.exists());
        assert!(!stage_path(&root).exists());
    }

    #[test]
    fn export_rejects_symlinked_knowledge_base_without_checkpointing_target() {
        use crate::chat::knowledge_base::{store, DocStatus, KnowledgeDocument};

        let workspace = tempfile::tempdir().unwrap();
        let outside = workspace.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let target_db = outside.join("store.db");
        let conn = store::open_db(&target_db).unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        store::insert_doc(
            &conn,
            &KnowledgeDocument {
                id: "doc_outside".into(),
                name: "outside.md".into(),
                size_bytes: 5,
                hash: "h".into(),
                chunk_count: 0,
                status: DocStatus::Ready,
                error: None,
                created_at: 1,
                source_url: None,
            },
        )
        .unwrap();
        let target_wal = target_db.with_extension("db-wal");
        let wal_len_before = fs::metadata(&target_wal).unwrap().len();
        assert!(wal_len_before > 0);

        // 1. Symlinked store.db inside a real knowledge_base/<kb_id> directory.
        let source_file_link = workspace.path().join("source_file_link");
        let kb_dir = source_file_link.join("knowledge_base/kb_link");
        fs::create_dir_all(&kb_dir).unwrap();
        let link_db = kb_dir.join("store.db");
        #[cfg(unix)]
        let file_linked = std::os::unix::fs::symlink(&target_db, &link_db).is_ok();
        #[cfg(windows)]
        let file_linked = std::os::windows::fs::symlink_file(&target_db, &link_db).is_ok();
        if file_linked {
            // Also place a dummy sidecar next to the link so checkpoint_for_backup would attempt a checkpoint.
            fs::write(kb_dir.join("store.db-wal"), b"marker").unwrap();
            let archive = workspace.path().join("file_link.zip");
            assert!(export(&source_file_link, &archive).is_err());
            assert!(!archive.exists());
            assert_eq!(fs::metadata(&target_wal).unwrap().len(), wal_len_before);
        }

        // 2. Symlinked top-level knowledge_base directory.
        let outside_kb_root = workspace.path().join("outside_kb_root");
        fs::create_dir_all(outside_kb_root.join("kb_real")).unwrap();
        let source_dir_link = workspace.path().join("source_dir_link");
        fs::create_dir_all(&source_dir_link).unwrap();
        let link_kb_dir = source_dir_link.join("knowledge_base");
        #[cfg(unix)]
        let dir_linked = std::os::unix::fs::symlink(&outside_kb_root, &link_kb_dir).is_ok();
        #[cfg(windows)]
        let dir_linked = std::os::windows::fs::symlink_dir(&outside_kb_root, &link_kb_dir).is_ok();
        if dir_linked {
            let archive = workspace.path().join("dir_link.zip");
            assert!(export(&source_dir_link, &archive).is_err());
            assert!(!archive.exists());
        }

        drop(conn);
    }

    #[test]
    fn merge_reimporting_cross_machine_archive_with_embedded_attachment_links_is_idempotent() {
        let workspace = tempfile::tempdir().unwrap();
        let machine_a = workspace.path().join("machine-a");
        let machine_b = workspace.path().join("machine-b");
        let archive = workspace.path().join("machine-a.zip");

        let a_att = machine_a
            .join("conversations")
            .join("conv_cross_attachments");
        fs::create_dir_all(&a_att).unwrap();
        fs::write(a_att.join("report.pdf"), b"pdf-bytes").unwrap();
        let embedded = format!(
            "请看附件 [report]({})",
            a_att.join("report.pdf").to_string_lossy()
        );
        let chat = serde_json::json!({
            "id": "conv_cross",
            "title": "跨机附件测试",
            "provider_id": "",
            "model": "",
            "created_at": 10,
            "updated_at": 20,
            "messages": [
                {"id": "m1", "role": "user", "content": embedded, "timestamp": 10},
                {"id": "m2", "role": "assistant", "content": "收到", "timestamp": 20}
            ]
        });
        fs::write(
            machine_a.join("conversations").join("conv_cross.json"),
            serde_json::to_vec(&chat).unwrap(),
        )
        .unwrap();
        export(&machine_a, &archive).unwrap();

        // First import into machine_b should import 1 conversation and rewrite embedded path.
        assert_eq!(prepare_merge(&machine_b, &archive).unwrap(), 1);
        restore_at_startup(&machine_b).unwrap();
        let live_json: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(machine_b.join("conversations").join("conv_cross.json")).unwrap(),
        )
        .unwrap();
        let live_content = live_json["messages"][0]["content"].as_str().unwrap();
        let expected_b_att = machine_b
            .join("conversations")
            .join("conv_cross_attachments")
            .join("report.pdf");
        assert!(
            live_content.contains(&expected_b_att.to_string_lossy().to_string()),
            "expected rewritten attachment path `{}` in `{live_content}`",
            expected_b_att.display()
        );

        // Second import of the exact same ZIP must skip cleanly (0 new conversations, no duplicate copy).
        assert_eq!(prepare_merge(&machine_b, &archive).unwrap(), 0);
        let ids: Vec<_> = fs::read_dir(machine_b.join("conversations"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".json"))
            .collect();
        assert_eq!(ids, vec!["conv_cross.json"]);
    }
}
