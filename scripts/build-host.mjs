// Keep the standalone profile separate so the second Cargo build cannot replace the first binary.
import { execFileSync } from 'node:child_process'
import { cpSync, existsSync, readFileSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../src-tauri/', import.meta.url))
const run = (command, args) => execFileSync(command, args, { cwd: root, encoding: 'utf8' })
const native = run('rustc', ['-vV']).match(/^host: (\S+)/m)?.[1]
const target = process.env.CARGO_BUILD_TARGET || native
if (!native || !/^[\w.-]+$/.test(target) || target === 'universal-apple-darwin') {
  throw new Error('Build the standalone host for one Rust platform at a time')
}
if (!existsSync(join(root, '../dist/index.html'))) throw new Error('Run npm run build:ui first')
const metadata = JSON.parse(run('cargo', ['metadata', '--format-version=1', '--no-deps', '--locked']))
const args = ['build', '--locked', '--profile', 'host', '--no-default-features', '--bin', 'kivio']
const explicit = target !== native || Boolean(process.env.CARGO_BUILD_TARGET)
if (explicit) args.push('--target', target)
execFileSync('cargo', args, { cwd: root, stdio: 'inherit' })

const output = join(metadata.target_directory, explicit ? target : '', 'host')
const suffix = target.includes('-windows-') ? '.exe' : ''
const executable = join(output, 'kivio' + suffix)

const { bundle: { resources } } = JSON.parse(readFileSync(join(root, 'tauri.conf.json'), 'utf8'))
for (const [source, name] of Object.entries(resources)) {
  if (!/^[a-z][a-z0-9-]*$/.test(name)) throw new Error('Invalid host resource directory')
  const destination = join(output, name)
  rmSync(destination, { recursive: true, force: true })
  cpSync(join(root, source), destination, { recursive: true })
}
console.log('Standalone host:', executable)
