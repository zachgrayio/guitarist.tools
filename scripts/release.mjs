#!/usr/bin/env node
/**
 * Release & Deploy CLI for guitarist.tools
 *
 * Cuts a synchronized semver release across package.json, src-tauri/tauri.conf.json,
 * and src-tauri/Cargo.toml, runs tests/lint/build + Rust backend tests, tags `vX.Y.Z`,
 * and pushes to GitHub — automatically triggering:
 *   1. Cross-platform Desktop builds (macOS ARM64 & Intel, Windows x64, Linux x64) + GitHub Release
 *   2. GitHub Pages web app deployment
 *
 * Usage:
 *   npm run release -- [patch|minor|major|X.Y.Z] [--dry-run] [--skip-checks] [--allow-dirty] [--local-build]
 *   npm run deploy:pages [-- --dry-run]
 */

import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { withCargoEnv } from './cargo-env.mjs';

const ROOT_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const PKG_PATH = resolve(ROOT_DIR, 'package.json');
const TAURI_CONF_PATH = resolve(ROOT_DIR, 'src-tauri/tauri.conf.json');
const CARGO_TOML_PATH = resolve(ROOT_DIR, 'src-tauri/Cargo.toml');
const CNAME_PATH = resolve(ROOT_DIR, 'public/CNAME');

const SEMVER_RE = /^(\d+)\.(\d+)\.(\d+)$/;

function parseArgs(argv) {
  let bump = 'patch';
  let dryRun = false;
  let pagesOnly = false;
  let skipChecks = false;
  let allowDirty = false;
  let localBuild = false;
  let help = false;

  for (const arg of argv) {
    if (arg === '--dry-run' || arg === '-n') dryRun = true;
    else if (arg === '--pages-only') pagesOnly = true;
    else if (arg === '--skip-checks') skipChecks = true;
    else if (arg === '--allow-dirty') allowDirty = true;
    else if (arg === '--local-build') localBuild = true;
    else if (arg === '--help' || arg === '-h') help = true;
    else if (!arg.startsWith('-')) bump = arg;
    else throw new Error(`Unknown flag: ${arg}. Run with --help for usage.`);
  }

  return { bump, dryRun, pagesOnly, skipChecks, allowDirty, localBuild, help };
}

function printHelp() {
  console.log(`
guitarist.tools Release & Deploy CLI

Usage:
  npm run release -- [patch|minor|major|X.Y.Z] [options]
  npm run deploy:pages

Options:
  --dry-run, -n     Preview every step without modifying files, committing, or pushing
  --pages-only      Verify, push current branch, and deploy GitHub Pages only (no version tag)
  --skip-checks     Skip local vitest, eslint, tsc/vite build, and cargo test checks
  --allow-dirty     Allow running with uncommitted working tree changes
  --local-build     Also build a desktop installer locally for the current OS via Tauri
  --help, -h        Show this help message
`.trim());
}

function computeNextVersion(currentVersion, bump) {
  const match = SEMVER_RE.exec(currentVersion.trim());
  if (!match) {
    throw new Error(`Current version "${currentVersion}" is not valid X.Y.Z semver.`);
  }
  const major = Number(match[1]);
  const minor = Number(match[2]);
  const patch = Number(match[3]);

  if (bump === 'patch') return `${major}.${minor}.${patch + 1}`;
  if (bump === 'minor') return `${major}.${minor + 1}.0`;
  if (bump === 'major') return `${major + 1}.0.0`;
  if (SEMVER_RE.test(bump)) return bump;

  throw new Error(`Invalid bump target "${bump}". Use patch, minor, major, or X.Y.Z.`);
}

function hasCommand(cmd) {
  const res = spawnSync(cmd, ['--version'], {
    cwd: ROOT_DIR,
    env: withCargoEnv(),
    stdio: 'ignore',
    shell: process.platform === 'win32',
  });
  return res.status === 0;
}

function runCmd(cmd, args, { dryRun = false, capture = false } = {}) {
  const rendered = [cmd, ...args].join(' ');
  if (dryRun && !capture) {
    console.log(`  [dry-run] $ ${rendered}`);
    return '';
  }
  if (!capture) {
    console.log(`  $ ${rendered}`);
  }
  return execFileSync(cmd, args, {
    cwd: ROOT_DIR,
    env: withCargoEnv(),
    encoding: 'utf8',
    stdio: capture ? ['ignore', 'pipe', 'pipe'] : 'inherit',
    shell: process.platform === 'win32',
  });
}

function parseGitHubRepo(remoteUrl) {
  const cleaned = remoteUrl.trim();
  const sshMatch = /github\.com[:/]([^/]+)\/([^/.]+?)(?:\.git)?$/i.exec(cleaned);
  if (!sshMatch) return null;
  return { owner: sshMatch[1], repo: sshMatch[2] };
}

function updateJsonVersion(filePath, nextVersion) {
  const raw = readFileSync(filePath, 'utf8');
  const parsed = JSON.parse(raw);
  parsed.version = nextVersion;
  writeFileSync(filePath, `${JSON.stringify(parsed, null, 2)}\n`, 'utf8');
}

function updateCargoTomlVersion(filePath, nextVersion) {
  const raw = readFileSync(filePath, 'utf8');
  const updated = raw.replace(
    /(\[package\][\s\S]*?\nversion\s*=\s*")[^"]+(")/,
    `$1${nextVersion}$2`,
  );
  if (updated === raw) {
    throw new Error(`Failed to locate [package] version in ${filePath}`);
  }
  writeFileSync(filePath, updated, 'utf8');
}

function runQualityChecks({ dryRun }) {
  console.log(
    '\n1. Running quality checks (Vitest, ESLint, Vite build, Rust fmt/clippy/tests)...',
  );
  runCmd('npm', ['run', 'test'], { dryRun });
  runCmd('npm', ['run', 'lint'], { dryRun });
  runCmd('npm', ['run', 'build'], { dryRun });
  if (hasCommand('cargo')) {
    runCmd('npm', ['run', 'rust:fmt:check'], { dryRun });
    runCmd('npm', ['run', 'rust:clippy'], { dryRun });
    runCmd('npm', ['run', 'rust:test'], { dryRun });
  } else {
    console.log('  (cargo not found locally — Rust checks will still run in GitHub Actions)');
  }
}

function printReleaseLinks(repoInfo, tag) {
  const customDomain = existsSync(CNAME_PATH) ? readFileSync(CNAME_PATH, 'utf8').trim() : '';
  console.log('\nDone!');
  if (repoInfo) {
    const base = `https://github.com/${repoInfo.owner}/${repoInfo.repo}`;
    console.log(`  Actions:  ${base}/actions`);
    if (tag) {
      console.log(`  Release:  ${base}/releases/tag/${tag}`);
    }
    const pagesUrl = customDomain
      ? `https://${customDomain}`
      : `https://${repoInfo.owner}.github.io/${repoInfo.repo}/`;
    console.log(`  Web App:  ${pagesUrl}`);
  }
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  const branch = runCmd('git', ['rev-parse', '--abbrev-ref', 'HEAD'], { capture: true }).trim();
  const remoteUrl = runCmd('git', ['remote', 'get-url', 'origin'], { capture: true }).trim();
  const repoInfo = parseGitHubRepo(remoteUrl);
  const dirtyFiles = runCmd('git', ['status', '--porcelain'], { capture: true }).trim();

  if (dirtyFiles && !opts.allowDirty && !opts.dryRun) {
    throw new Error(
      'Working tree has uncommitted changes. Commit or stash them first (or pass --allow-dirty).',
    );
  }

  if (opts.pagesOnly) {
    console.log(`Deploying GitHub Pages from branch "${branch}"${opts.dryRun ? ' (DRY RUN)' : ''}...`);
    if (!opts.skipChecks) runQualityChecks({ dryRun: opts.dryRun });

    console.log('\n2. Pushing branch & triggering GitHub Pages deploy...');
    runCmd('git', ['push', 'origin', branch], { dryRun: opts.dryRun });
    if (hasCommand('gh')) {
      runCmd('gh', ['workflow', 'run', 'deploy.yml', '--ref', branch], { dryRun: opts.dryRun });
    }
    printReleaseLinks(repoInfo, null);
    return;
  }

  const pkg = JSON.parse(readFileSync(PKG_PATH, 'utf8'));
  const currentVersion = pkg.version;
  const nextVersion = computeNextVersion(currentVersion, opts.bump);
  const tag = `v${nextVersion}`;

  const existingTag = runCmd('git', ['tag', '-l', tag], { capture: true }).trim();
  if (existingTag === tag) {
    throw new Error(`Git tag "${tag}" already exists. Choose a newer version.`);
  }

  console.log(
    `Cutting release ${currentVersion} -> ${nextVersion} (${tag}) on branch "${branch}"${
      opts.dryRun ? ' (DRY RUN)' : ''
    }`,
  );

  if (!opts.skipChecks) runQualityChecks({ dryRun: opts.dryRun });

  console.log(`\n2. Syncing version ${nextVersion} across package.json, tauri.conf.json, and Cargo.toml...`);
  if (opts.dryRun) {
    console.log(`  [dry-run] update package.json -> ${nextVersion}`);
    console.log(`  [dry-run] update src-tauri/tauri.conf.json -> ${nextVersion}`);
    console.log(`  [dry-run] update src-tauri/Cargo.toml -> ${nextVersion}`);
  } else {
    updateJsonVersion(PKG_PATH, nextVersion);
    updateJsonVersion(TAURI_CONF_PATH, nextVersion);
    updateCargoTomlVersion(CARGO_TOML_PATH, nextVersion);
    if (hasCommand('cargo')) {
      runCmd('cargo', ['check', '--manifest-path', 'src-tauri/Cargo.toml'], { dryRun: false });
    }
  }

  if (opts.localBuild) {
    console.log('\n2b. Building local desktop bundle...');
    runCmd('npm', ['run', 'tauri:build'], { dryRun: opts.dryRun });
  }

  console.log(`\n3. Committing, tagging ${tag}, and pushing to origin (triggers macOS, Windows, Linux & Pages CI)...`);
  const filesToStage = ['package.json', 'src-tauri/tauri.conf.json', 'src-tauri/Cargo.toml'];
  if (existsSync(resolve(ROOT_DIR, 'src-tauri/Cargo.lock'))) {
    filesToStage.push('src-tauri/Cargo.lock');
  }
  runCmd('git', ['add', ...filesToStage], { dryRun: opts.dryRun });
  runCmd('git', ['commit', '-m', `chore(release): ${tag}`], { dryRun: opts.dryRun });
  runCmd('git', ['tag', '-a', tag, '-m', `Release ${tag}`], { dryRun: opts.dryRun });
  runCmd('git', ['push', 'origin', branch], { dryRun: opts.dryRun });
  runCmd('git', ['push', 'origin', tag], { dryRun: opts.dryRun });

  printReleaseLinks(repoInfo, tag);
}

try {
  main();
} catch (err) {
  console.error(`\nRelease failed: ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
}
