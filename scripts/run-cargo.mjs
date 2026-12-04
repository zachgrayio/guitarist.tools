#!/usr/bin/env node
/**
 * Cross-platform launcher for `cargo` that ensures `~/.cargo/bin` is on PATH
 * on macOS, Windows, and Linux without relying on POSIX shell syntax.
 */
import { spawnSync } from 'node:child_process';
import { withCargoEnv } from './cargo-env.mjs';

const cargoBin = process.platform === 'win32' ? 'cargo.exe' : 'cargo';
const res = spawnSync(cargoBin, process.argv.slice(2), {
  stdio: 'inherit',
  env: withCargoEnv(),
});

if (res.error) {
  console.error(`Failed to execute ${cargoBin}: ${res.error.message}`);
  process.exit(1);
}

process.exit(res.status ?? 1);
