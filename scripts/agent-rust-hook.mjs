#!/usr/bin/env node
/**
 * Post-edit hook for coding agents (Claude Code, etc.):
 * When an edited file is inside `src-tauri/` and ends with `.rs`, runs `rustfmt`
 * on that file and checks `cargo clippy` so formatting and lint issues surface immediately.
 */
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { withCargoEnv } from './cargo-env.mjs';

let raw = '';
try {
  raw = readFileSync(0, 'utf8');
} catch {
  process.exit(0);
}

if (!raw.trim()) {
  process.exit(0);
}

let payload;
try {
  payload = JSON.parse(raw);
} catch {
  process.exit(0);
}

const filePath =
  payload?.tool_input?.file_path ??
  payload?.tool_input?.path ??
  payload?.tool_input?.Path ??
  '';

if (typeof filePath !== 'string' || !filePath.endsWith('.rs')) {
  process.exit(0);
}

const normalized = filePath.replace(/\\/g, '/');
if (!normalized.includes('src-tauri/')) {
  process.exit(0);
}

const env = withCargoEnv();
const rustfmtBin = process.platform === 'win32' ? 'rustfmt.exe' : 'rustfmt';
const cargoBin = process.platform === 'win32' ? 'cargo.exe' : 'cargo';

const fmtRes = spawnSync(rustfmtBin, ['--edition', '2024', resolve(filePath)], {
  stdio: 'inherit',
  env,
});
if (fmtRes.status !== 0) {
  process.exit(fmtRes.status ?? 1);
}

const clippyRes = spawnSync(
  cargoBin,
  ['clippy', '--manifest-path', 'src-tauri/Cargo.toml', '--all-targets', '--', '-D', 'warnings'],
  {
    stdio: 'inherit',
    env,
  },
);
process.exit(clippyRes.status ?? 1);
