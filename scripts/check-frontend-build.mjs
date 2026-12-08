#!/usr/bin/env node
// 检查 dist/ 是不是「当前前端源码」构建出来的最新产物。
//
// 要防的问题：前端资源由 tauri::generate_context!() 在编译期用 include_bytes! 嵌进二进制。
// 源码改了但 dist 没重新生成（残留的旧 dist、rust-cache 还原的 target/、mtime 倒挂……），
// 打出来的安装包里就是旧前端 —— 代码看起来提交了却「改了没生效」。
//
// 判定方式（无参数，根目录取 process.cwd()，只用 Node 内置模块）：
//   1. dist/index.html 必须存在，且引用的本地产物必须都在；
//   2. 最新输入 mtime 不得晚于最新产物 mtime —— 只要有任何源码比最新的产物还新，
//      这轮 dist 就不是从当前源码编出来的。
//      注意用「最新产物」而不是「最旧产物」：public/ 下原样拷贝进 dist 的文件
//      （pdfjs/、agent-icons/ 等）会保留源文件的旧 mtime，拿最旧产物比会误报。
// 通过时只打一行摘要，失败时列出证据并以退出码 1 结束。

import fs from 'node:fs';
import path from 'node:path';

const root = process.cwd();
const distDir = path.join(root, 'dist');
const distIndex = path.join(distDir, 'index.html');

// 前端源码输入：目录递归 + 单文件；tailwind.config.* 只在存在时才算。
const INPUT_DIRS = ['src', 'public'];
const INPUT_FILES = [
  'index.html',
  'vite.config.ts',
  'postcss.config.cjs',
  'tailwind.config.js',
  'tailwind.config.cjs',
  'tailwind.config.mjs',
  'tailwind.config.ts',
  'package.json',
];
const SKIP_DIR_NAMES = new Set(['node_modules', '__tests__']);
const SKIP_FILE_NAME = /\.(test|spec)\./;

const toPosix = (file) => path.relative(root, file).split(path.sep).join('/');
const iso = (mtimeMs) => new Date(mtimeMs).toISOString();

function isDir(target) {
  try {
    return fs.statSync(target).isDirectory();
  } catch {
    return false;
  }
}

function isFile(target) {
  try {
    return fs.statSync(target).isFile();
  } catch {
    return false;
  }
}

function walk(startDir, skipDirName, skipFileName) {
  const found = [];
  const stack = [startDir];
  while (stack.length > 0) {
    const current = stack.pop();
    let entries;
    try {
      entries = fs.readdirSync(current, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const full = path.join(current, entry.name);
      if (entry.isDirectory()) {
        if (skipDirName && skipDirName.has(entry.name)) continue;
        stack.push(full);
      } else if (entry.isFile()) {
        if (skipFileName && skipFileName.test(entry.name)) continue;
        found.push(full);
      }
    }
  }
  return found;
}

function withMtime(files) {
  const items = [];
  for (const file of files) {
    try {
      items.push({ rel: toPosix(file), mtime: fs.statSync(file).mtimeMs });
    } catch {
      // 构建/清理过程中消失的文件直接忽略
    }
  }
  return items;
}

function printEvidence(lines) {
  for (const line of lines) console.error(line);
}

function abort(lines) {
  printEvidence(lines);
  process.exit(1);
}

if (!isFile(distIndex)) {
  abort([
    '✗ 找不到 dist/index.html，前端还没构建。',
    '  请先运行 `npm run build:ui`（打包由 tauri 的 beforeBuildCommand 自动执行同一步）。',
  ]);
}

const inputFiles = [];
for (const dir of INPUT_DIRS) {
  const abs = path.join(root, dir);
  if (isDir(abs)) inputFiles.push(...walk(abs, SKIP_DIR_NAMES, SKIP_FILE_NAME));
}
for (const rel of INPUT_FILES) {
  const abs = path.join(root, rel);
  if (isFile(abs)) inputFiles.push(abs);
}

const inputs = withMtime(inputFiles);
const products = withMtime(walk(distDir, null, null));

if (products.length === 0) {
  abort([
    '✗ dist/ 里没有任何产物文件。',
    '  请先运行 `npm run build:ui`。',
  ]);
}

// ── 完整性：index.html 引用的本地产物必须存在 ───────────────────────────────
// 单看 mtime 抓不到「只丢了个 index.html」的残缺 dist（touch 一下 mtime 就新了），
// 所以额外核对入口 HTML 引用的脚本/样式/图标是否真的在 dist 里。
const html = fs.readFileSync(distIndex, 'utf8');
const refs = [];
for (const match of html.matchAll(/(?:src|href)\s*=\s*["']([^"']+)["']/gi)) {
  const raw = match[1].trim();
  if (/^(?:[a-z]+:)?\/\//i.test(raw) || /^(?:data|mailto|tel|blob):/i.test(raw) || raw.startsWith('#')) continue;
  refs.push(raw.split(/[?#]/)[0]);
}

const missingRefs = [];
for (const ref of refs) {
  const relative = ref.replace(/^\.?\//, '');
  if (!isFile(path.join(distDir, relative))) missingRefs.push(ref);
}
const builtRefs = refs.filter((ref) => /\.(?:m?js|cjs|css)$/i.test(ref));

if (refs.length === 0 || builtRefs.length === 0 || missingRefs.length > 0) {
  const lines = ['✗ dist 不是一次完整的前端构建，改动没有编进安装包。'];
  if (refs.length === 0 || builtRefs.length === 0) {
    lines.push('  dist/index.html 没有引用任何本地 JS/CSS 产物（vite build 的出口文件不会长这样）。');
  }
  for (const ref of missingRefs.slice(0, 5)) {
    lines.push(`  缺失产物: ${ref}`);
  }
  lines.push('  请重新运行 `npm run build:ui`。');
  abort(lines);
}

// ── 新鲜度：最新输入 mtime 不得晚于最新产物 mtime ───────────────────────────
const newestInput = inputs.reduce((a, b) => (b.mtime > a.mtime ? b : a));
const newestProduct = products.reduce((a, b) => (b.mtime > a.mtime ? b : a));

if (newestInput.mtime > newestProduct.mtime) {
  const newestProducts = [...products].sort((a, b) => b.mtime - a.mtime).slice(0, 3);
  const newestInputs = [...inputs].sort((a, b) => b.mtime - a.mtime).slice(0, 5);
  const lines = [
    '✗ dist 陈旧，改动没有编进安装包。',
    `  最新输入: ${iso(newestInput.mtime)}  ${newestInput.rel}`,
    `  最新产物: ${iso(newestProduct.mtime)}  ${newestProduct.rel}`,
    '  判定依据: 入口与打包产物由 vite 构建重写；最新源码比最新产物还新，',
    '            说明这轮 dist 不是从当前源码编出来的。',
    '  dist 里最新的 3 个产物文件:',
  ];
  for (const item of newestProducts) lines.push(`    ${iso(item.mtime)}  ${item.rel}`);
  lines.push('  最新的 5 个输入文件:');
  for (const item of newestInputs) lines.push(`    ${iso(item.mtime)}  ${item.rel}`);
  lines.push('  请重新运行 `npm run build:ui` 后再打包（否则二进制里嵌的是旧前端）。');
  abort(lines);
}

console.log(
  `✓ [check-frontend-build] dist 产物 ${products.length} 个文件；最新输入 ${iso(newestInput.mtime)}（${newestInput.rel}）；最新产物 ${iso(newestProduct.mtime)}`,
);
