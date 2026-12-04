#!/usr/bin/env node
/**
 * Cross-platform launcher for `tauri` CLI that ensures `~/.cargo/bin` is on PATH
 * on macOS, Windows, and Linux without relying on POSIX shell syntax.
 */
import { spawnSync } from 'node:child_process';
import { resolve } from 'node:path';
import { withCargoEnv } from './cargo-env.mjs';

const env = withCargoEnv();

function requestedBundles(args) {
  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i];
    if (arg === '--bundles' || arg === '-b') {
      return args[i + 1] ?? '';
    }
    if (arg.startsWith('--bundles=')) {
      return arg.slice('--bundles='.length);
    }
  }
  return null;
}

const tauriArgs = process.argv.slice(2);
if (process.platform === 'linux' && tauriArgs[0] === 'build') {
  const bundles = requestedBundles(tauriArgs);
  const includesAppImage =
    bundles === null || bundles.split(',').some((bundle) => bundle.trim() === 'appimage');
  if (includesAppImage) {
    env.GUITARIST_LINUX_APPIMAGE_BUILD = '1';
  }
}

// Tauri's macOS bundler checks `std::env::var(...).is_ok()`, so empty-string secrets from CI
// (e.g. `APPLE_CERTIFICATE=""`) would otherwise trigger `security import` / notarization failures.
for (const key of [
  'APPLE_CERTIFICATE',
  'APPLE_CERTIFICATE_PASSWORD',
  'APPLE_ID',
  'APPLE_PASSWORD',
  'APPLE_TEAM_ID',
  'APPLE_API_ISSUER',
  'APPLE_API_KEY',
  'APPLE_API_KEY_PATH',
]) {
  if (typeof env[key] === 'string' && env[key].trim() === '') {
    delete env[key];
  }
}

const tauriBin = resolve(
  process.cwd(),
  'node_modules',
  '.bin',
  process.platform === 'win32' ? 'tauri.cmd' : 'tauri',
);

const res = spawnSync(tauriBin, tauriArgs, {
  stdio: 'inherit',
  env,
  shell: process.platform === 'win32',
});

process.exit(res.status ?? 1);
