import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import {
  checkAppStateEncapsulation,
  checkChatExecutionOwnership,
  checkCssInvariants,
  checkIpcEnvironmentScoping,
  checkMarkdownLinks,
  checkNoNewKeyringUsage,
  checkSqliteOpenCentralized,
  checkTsMotionAndScrollbarInvariants,
  validateCommitMessage,
} from './check-engineering-invariants.mjs'

function makeTempWorkspace(files) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kivio-invariants-'))
  for (const [rel, content] of Object.entries(files)) {
    const full = path.join(root, rel)
    fs.mkdirSync(path.dirname(full), { recursive: true })
    fs.writeFileSync(full, content, 'utf8')
  }
  return root
}

test('rejects scrollbar-width/scrollbar-color declarations but allows comments', () => {
  const root = makeTempWorkspace({
    'src/chat/good.css': '/* never write scrollbar-width: thin */\n.box { overflow: auto; }\n',
    'src/chat/bad.css': '.pane { scrollbar-width: thin; }\n',
  })
  const issues = checkCssInvariants(root)
  assert.equal(issues.length, 1)
  assert.equal(issues[0].kind, 'css_scrollbar_override')
  assert.equal(issues[0].file, 'src/chat/bad.css')
})

test('rejects page CSS overriding shared control skin while allowing layout width', () => {
  const root = makeTempWorkspace({
    'src/styles/settings-02-pages.css': '.kv-btn { height: 28px; border-radius: 6px; }\n',
    'src/chat/layoutOnly.css': '.toolbar > .kv-input { width: 100%; flex: 1; }\n.toolbar .kv-icon-btn > svg { width: 16px; }\n',
    'src/chat/restyle.css': '.my-page .kv-btn { background: red; height: 40px; }\n',
  })
  const issues = checkCssInvariants(root)
  assert.equal(issues.length, 1)
  assert.equal(issues[0].kind, 'css_shared_control_restyle')
  assert.equal(issues[0].file, 'src/chat/restyle.css')
})

test('rejects transition-all and hardcoded duration-N in TSX', () => {
  const root = makeTempWorkspace({
    'src/chat/Good.tsx': 'export const A = () => <div className="transition-colors duration-[var(--kv-dur-fast)] ease-kv-out" />\n',
    'src/chat/Bad.tsx': 'export const B = () => <div className="transition-all duration-150" />\n',
  })
  const issues = checkTsMotionAndScrollbarInvariants(root)
  assert.deepEqual(issues.map((i) => i.kind).sort(), ['motion_hardcoded_duration', 'motion_transition_all'])
})

test('rejects public Mutex/RwLock/Atomic/Map fields on AppState and sibling managed states', () => {
  const root = makeTempWorkspace({
    'src-tauri/src/state.rs': [
      'pub struct AppState {',
      '    settings: RwLock<Settings>,',
      '    pub leaked_lock: std::sync::Mutex<Vec<String>>,',
      '}',
    ].join('\n'),
    'src-tauri/src/im/mod.rs': [
      'pub struct ImGateway {',
      '    pub leaked_map: std::collections::HashMap<String, String>,',
      '}',
    ].join('\n'),
  })
  const issues = checkAppStateEncapsulation(root)
  assert.equal(issues.length, 2)
  assert.deepEqual(
    issues.map((i) => i.file).sort(),
    ['src-tauri/src/im/mod.rs', 'src-tauri/src/state.rs'],
  )
})

test('checks relative markdown links', () => {
  const root = makeTempWorkspace({
    'AGENTS.md': 'See [missing](docs/does-not-exist.md) and [ok](CONTEXT.md#lang).\n',
    'CONTEXT.md': '# Kivio\n',
  })
  const issues = checkMarkdownLinks(root, ['AGENTS.md'])
  assert.equal(issues.length, 1)
  assert.equal(issues[0].kind, 'broken_markdown_link')
})

test('rejects new OS keyring usage outside legacy provider_oauth migration', () => {
  const root = makeTempWorkspace({
    'src-tauri/src/provider_oauth.rs': 'fn legacy() { let _ = keyring::Entry::new("svc", "id"); }\n',
    'src-tauri/src/im/good.rs': '// never use keyring::Entry here\npub fn ok() {}\n',
    'src-tauri/src/im/bad.rs': 'pub fn save() { let _ = keyring::Entry::new("svc", "id"); }\n',
    'crates/kivio-agent-sdk/src/bad.rs': 'use keyring::Entry;\n',
  })
  const issues = checkNoNewKeyringUsage(root)
  assert.equal(issues.length, 2)
  assert.deepEqual(
    issues.map((i) => i.file).sort(),
    ['crates/kivio-agent-sdk/src/bad.rs', 'src-tauri/src/im/bad.rs'],
  )
})

test('validates commit subject format and external-project mimicry ban', () => {
  assert.deepEqual(validateCommitMessage('feat(chat): preserve scroll anchor when collapsing tool cluster'), [])
  assert.deepEqual(validateCommitMessage('fix(agent): retry Pi CLI reconnect on broken pipe'), [])
  assert.equal(validateCommitMessage('updated chat stuff').length, 1)
  assert.equal(validateCommitMessage('feat(chat): modeled on T3 Code sidebar layout').length, 1)
  assert.equal(validateCommitMessage('refactor(agent): 对齐 OMP 的子代理生命周期').length, 1)
})

test('CLI adapters may stream progress but Chat owns lifecycle and message commits', () => {
  const root = makeTempWorkspace({
    'src-tauri/src/external_agents/run.rs': 'emit_run_event(); // finish_run is owned by Chat\n',
    'src-tauri/src/external_agents/session/example.rs': 'use crate::chat::protocol::finish_run;\npush_assistant_message();',
    'src-tauri/src/external_agents/run_regression_tests.rs': 'register_run();',
    'src-tauri/src/chat/commands/reply.rs': 'ChatReplyGuard::admit();',
  })
  const issues = checkChatExecutionOwnership(root)
  assert.deepEqual(issues.map(({ line }) => line), [1, 2])
  assert.ok(issues.every(({ kind, file }) => kind === 'chat_turn_ownership' && file.endsWith('session/example.rs')))
})

test('rejects bare Connection::open and Connection::open_with_flags in production Rust code', () => {
  const root = makeTempWorkspace({
    'src-tauri/src/bad_open.rs': [
      'use rusqlite::Connection;',
      'pub fn a(p: &std::path::Path) { let _ = Connection::open(p); }',
      'pub fn b(p: &std::path::Path) { let _ = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY); }',
      'pub fn e(p: &std::path::Path) { let _ = Connection::open_with_flags_and_vfs(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY, "unix-none"); }',
    ].join('\n'),
    'crates/kivio-work/src/bad_flags.rs': [
      'pub fn c(p: &std::path::Path) {',
      '    let _ = Connection::open_with_flags(',
      '        p,',
      '        OpenFlags::SQLITE_OPEN_READ_WRITE,',
      '    );',
      '}',
      'pub fn d(p: &std::path::Path) { let _ = rusqlite::Connection::open(p); }',
    ].join('\n'),
    'src-tauri/src/ok_helpers.rs': [
      'pub fn ok_mem() { let _ = Connection::open_in_memory(); }',
      'pub fn ok_helper(p: &std::path::Path) { let _ = kivio_host_core::sqlite::open_owned_rw(p, Default::default()); }',
      'pub fn ok_comments_and_strings() {',
      '    // Connection::open("line comment")',
      '    /* outer /* Connection::open("nested comment") */ Connection::open_with_flags("still comment") */',
      '    let _ = "Connection::open(\\"string\\")";',
      '    let _ = r#"Connection::open_with_flags("raw string")"#;',
      '}',
    ].join('\n'),
  })
  const issues = checkSqliteOpenCentralized(root)
  assert.deepEqual(
    issues.map(({ kind, file, line }) => ({ kind, file, line })).sort((a, b) => a.file.localeCompare(b.file) || a.line - b.line),
    [
      { kind: 'sqlite_direct_open_forbidden', file: 'crates/kivio-work/src/bad_flags.rs', line: 2 },
      { kind: 'sqlite_direct_open_forbidden', file: 'crates/kivio-work/src/bad_flags.rs', line: 7 },
      { kind: 'sqlite_direct_open_forbidden', file: 'src-tauri/src/bad_open.rs', line: 2 },
      { kind: 'sqlite_direct_open_forbidden', file: 'src-tauri/src/bad_open.rs', line: 3 },
      { kind: 'sqlite_direct_open_forbidden', file: 'src-tauri/src/bad_open.rs', line: 4 },
    ],
  )
})

test('allows excluded SQLite owner files, link-server crate, and dedicated test files', () => {
  const root = makeTempWorkspace({
    'crates/kivio-host-core/src/sqlite.rs': 'pub fn open(p: &Path) { let _ = Connection::open_with_flags(p, flags); }\n',
    'crates/kivio-host-core/src/ownership.rs': 'pub fn probe(p: &Path) { let _ = Connection::open(p); }\n',
    'crates/kivio-link-server/src/db.rs': 'pub fn open(p: &Path) { let _ = Connection::open(p); }\n',
    'crates/kivio-work/src/store_tests.rs': 'fn t() { let _ = Connection::open("x"); }\n',
    'src-tauri/src/chat/tests.rs': 'fn t() { let _ = Connection::open("x"); }\n',
    'crates/kivio-chat-core/tests/integration.rs': 'fn t() { let _ = rusqlite::Connection::open("x"); }\n',
    'src-tauri/src/chat/tests/helpers.rs': 'fn t() { let _ = Connection::open_with_flags("x", f); }\n',
    'src-tauri/src/protests.rs': 'pub fn run(p: &Path) { let _ = Connection::open(p); }\n',
  })
  assert.deepEqual(
    checkSqliteOpenCentralized(root).map(({ file, line }) => ({ file, line })),
    [{ file: 'src-tauri/src/protests.rs', line: 1 }],
  )
})

test('ignores #[cfg(test)] items while catching production code before and after tricky braces/comments/strings', () => {
  const root = makeTempWorkspace({
    'src-tauri/src/mixed.rs': [
      '#[cfg(test)]',
      'mod tests {',
      '    fn with_braces_in_literals() {',
      '        let _ = "}}}";',
      '        let _ = r#"}}}"#;',
      '        let _ = \'}\';',
      '        /* } /* } */ } */',
      '        // }',
      '        let _ = Connection::open("inside mod tests");',
      '    }',
      '}',
      '',
      '#[cfg(test)]',
      '#[allow(dead_code)]',
      'pub(crate) fn test_helper<T, U>(x: T) -> Result<(), String>',
      'where',
      '    T: Clone,',
      '    U: std::fmt::Debug,',
      '{',
      '    let _ = rusqlite::Connection::open_with_flags("in helper", flags);',
      '    Ok(())',
      '}',
      '',
      '#[cfg(all(test, unix))]',
      'fn unix_test() { let _ = Connection::open("unix test"); }',
      '',
      '#[cfg(test)]',
      'mod external_tests;',
      '',
      'enum Kind {',
      '    #[cfg(test)]',
      '    TestOnly,',
      '    Prod,',
      '}',
      '',
      'fn match_arms(k: Kind) {',
      '    match k {',
      '        #[cfg(test)]',
      '        Kind::TestOnly => { let _ = Connection::open("match arm"); }',
      '        Kind::Prod => { let _ = Connection::open("real prod violation"); }',
      '    }',
      '}',
      '',
      '#[cfg(not(test))]',
      'fn prod_only() { let _ = Connection::open("cfg not test is prod"); }',
      '',
      '#[cfg(any(test, feature = "desktop"))]',
      'fn desktop_or_test() { let _ = Connection::open("any feature is prod"); }',
      '',
      'fn prod_with_commented_cfg_test() {',
      '    // #[cfg(test)]',
      '    let _ = "#[cfg(test)]";',
      '    let _ = Connection::open("must not be hidden by comment or string");',
      '}',
    ].join('\n'),
  })
  const issues = checkSqliteOpenCentralized(root)
  assert.deepEqual(
    issues.map(({ file, line }) => ({ file, line })),
    [
      { file: 'src-tauri/src/mixed.rs', line: 40 },
      { file: 'src-tauri/src/mixed.rs', line: 45 },
      { file: 'src-tauri/src/mixed.rs', line: 48 },
      { file: 'src-tauri/src/mixed.rs', line: 53 },
    ],
  )
})

test('rejects bare invoke/invokeLocalHost for SessionBasic and OwnerFullDevice commands while allowing invokeEntity and local-only tiers', () => {
  const root = makeTempWorkspace({
    'crates/kivio-remote/src/remote_web/policy.rs': [
      'pub const COMMAND_POLICIES: &[CommandPolicy] = &[',
      '    local_physical("open_external", false),',
      '    local_admin_ipc("webdav_load", true),',
      '    session_basic("notes_list", true),',
      '    session_basic_full_scope("chat_stop_run", false, ReceiptRequirement::Required),',
      '    session_basic_receipt_required("market_install"),',
      '    policy("kivio_command_status", CommandTier::SessionBasic, true, ReceiptRequirement::Forbidden, false, true),',
      '    owner_full_device("dock_fs_write", false, ReceiptRequirement::Required),',
      '    session_basic("list_system_fonts", true),',
      '];',
    ].join('\n'),
    'src/api/good.ts': [
      "import { invokeEntity, invokeLocalHost, invokeEntity as invoke } from './environmentIpc'",
      "export const a = () => invokeEntity('notes_list')",
      "export const b = () => invoke('market_install')",
      "export const c = () => invokeLocalHost('open_external')",
      "export const d = () => invokeLocalHost('webdav_load')",
      "export const e = () => invokeLocalHost('list_system_fonts')",
    ].join('\n'),
    'src/api/environmentIpc.ts': [
      "import { invoke } from '@tauri-apps/api/core'",
      "export const lowLevel = () => invoke('notes_list')",
    ].join('\n'),
    'src/api/bad.ts': [
      "import { invoke, invokeLocalHost as localInvoke } from './environmentIpc'",
      "import * as core from '@tauri-apps/api/core'",
      "export const a = () => invoke('notes_list')",
      "export const b = () => localInvoke('dock_fs_write')",
      "export const c = () => core.invoke('kivio_command_status')",
    ].join('\n'),
    'src/chat/api.ts': [
      "import { invokeLocalHost } from '../api/environmentIpc'",
      "export const stop = () => invokeLocalHost('chat_stop_run')",
    ].join('\n'),
    'src/api/bad.test.ts': [
      "import { invoke } from './environmentIpc'",
      "export const t = () => invoke('notes_list')",
    ].join('\n'),
  })
  const issues = checkIpcEnvironmentScoping(root)
  assert.deepEqual(
    issues.map(({ kind, file, line }) => ({ kind, file, line })).sort((a, b) => a.file.localeCompare(b.file) || a.line - b.line),
    [
      { kind: 'ipc_unscoped_entity_command', file: 'src/api/bad.ts', line: 3 },
      { kind: 'ipc_unscoped_entity_command', file: 'src/api/bad.ts', line: 4 },
      { kind: 'ipc_unscoped_entity_command', file: 'src/api/bad.ts', line: 5 },
      { kind: 'ipc_unscoped_entity_command', file: 'src/chat/api.ts', line: 2 },
    ],
  )
})
