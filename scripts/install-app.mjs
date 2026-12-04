#!/usr/bin/env node
/**
 * Cross-platform local desktop app builder & installer for guitarist.tools.
 *
 * Detects the current OS (macOS, Windows, Linux), builds the native Tauri release
 * bundle for this platform, and installs it into the OS applications location:
 *   - macOS:   builds `.app` and installs to `/Applications/Guitarist Tools.app`
 *              (falls back to `~/Applications` if `/Applications` is not writable)
 *   - Windows: builds NSIS `.exe` installer and launches it
 *   - Linux:   builds `.AppImage` and installs to `~/.local/bin/guitarist-tools`
 *              with a desktop launcher entry in `~/.local/share/applications/`
 *
 * Usage:
 *   npm run install [-- --skip-build] [-- --open] [-- --dry-run]
 */

import { execFileSync, spawnSync } from 'node:child_process';
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { withCargoEnv } from './cargo-env.mjs';

// Critical safety guard: npm invokes a script named "install" automatically during
// `npm install` / `npm ci`. Only execute when explicitly invoked via `npm run install`
// (or directly via `node scripts/install-app.mjs`).
const npmCmd = process.env.npm_command;
if (npmCmd && npmCmd !== 'run-script' && npmCmd !== 'run') {
  process.exit(0);
}

const ROOT_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const TAURI_CONF_PATH = resolve(ROOT_DIR, 'src-tauri/tauri.conf.json');
const BUNDLE_DIR = resolve(ROOT_DIR, 'src-tauri/target/release/bundle');

function parseArgs(argv) {
  let skipBuild = false;
  let skipSidecars = false;
  let nativeCpu = false;
  let openAfter = false;
  let dryRun = false;
  let help = false;

  for (const arg of argv) {
    if (arg === '--skip-build') skipBuild = true;
    else if (arg === '--skip-sidecars') skipSidecars = true;
    else if (arg === '--native-cpu') nativeCpu = true;
    else if (arg === '--open' || arg === '--launch') openAfter = true;
    else if (arg === '--dry-run' || arg === '-n') dryRun = true;
    else if (arg === '--help' || arg === '-h') help = true;
    else throw new Error(`Unknown flag: ${arg}. Run with --help for usage.`);
  }

  return { skipBuild, skipSidecars, nativeCpu, openAfter, dryRun, help };
}

function printHelp() {
  console.log(
    `
Guitarist Tools — Platform App Installer

Builds the native Tauri desktop app for the current OS (${process.platform}) and installs it.

Usage:
  npm run install [-- [options]]
  npm run install:app [-- [options]]

Options:
  --skip-build     Install an already-built release bundle without running tauri build
  --skip-sidecars  Skip staging bundled ffmpeg/ffprobe sidecars
  --native-cpu     Optimize the local Rust build for this machine's CPU (-C target-cpu=native)
  --open           Launch the installed app after installation completes
  --dry-run, -n    Preview every step without building or modifying installed files
  --help, -h       Show this help message
`.trim(),
  );
}

function runCmd(cmd, args, { dryRun = false, allowFail = false, extraEnv = {} } = {}) {
  const rendered = [cmd, ...args.map((a) => (a.includes(' ') ? `"${a}"` : a))].join(' ');
  if (dryRun) {
    console.log(`  [dry-run] $ ${rendered}`);
    return true;
  }
  console.log(`  $ ${rendered}`);
  try {
    execFileSync(cmd, args, {
      cwd: ROOT_DIR,
      env: withCargoEnv(extraEnv),
      stdio: 'inherit',
      shell: process.platform === 'win32',
    });
    return true;
  } catch (err) {
    if (allowFail) return false;
    throw err;
  }
}

function findNewestByExtension(dir, ext) {
  if (!existsSync(dir)) return null;
  const matches = readdirSync(dir)
    .filter((name) => name.toLowerCase().endsWith(ext.toLowerCase()))
    .map((name) => {
      const fullPath = join(dir, name);
      return { fullPath, mtimeMs: statSync(fullPath).mtimeMs };
    })
    .sort((a, b) => b.mtimeMs - a.mtimeMs);
  return matches[0]?.fullPath ?? null;
}

function readTauriConfig() {
  const raw = readFileSync(TAURI_CONF_PATH, 'utf8');
  return JSON.parse(raw);
}

function runTauriBuild(bundles, dryRun, skipSidecars = false, nativeCpu = false) {
  if (!skipSidecars) {
    console.log('\n0. Staging bundled standalone sidecars (FFmpeg, FFprobe)...');
    runCmd('node', ['scripts/fetch-sidecars.mjs'], { dryRun });
  }
  console.log(`\n1. Building native Tauri release bundle (${bundles}) for ${process.platform}...`);
  const extraEnv = nativeCpu ? { GUITARIST_NATIVE_CPU: '1' } : {};
  runCmd('node', ['scripts/run-tauri.mjs', 'build', '--bundles', bundles], { dryRun, extraEnv });
}

function installMacOS(tauriConf, opts) {
  const productName = tauriConf.productName || 'Guitarist Tools';
  const appName = `${productName}.app`;
  const sourceApp = resolve(BUNDLE_DIR, 'macos', appName);

  if (!opts.skipBuild) {
    runTauriBuild('app', opts.dryRun, opts.skipSidecars, opts.nativeCpu);
  }

  if (!opts.dryRun && !existsSync(sourceApp)) {
    throw new Error(
      `Built app bundle not found at "${sourceApp}". Re-run without --skip-build.`,
    );
  }

  // Prefer /Applications, fall back to ~/Applications if /Applications is not writable
  let targetDir = '/Applications';
  if (!opts.dryRun) {
    const probe = spawnSync('test', ['-w', targetDir]);
    if (probe.status !== 0) {
      targetDir = resolve(homedir(), 'Applications');
      mkdirSync(targetDir, { recursive: true });
    }
  }
  const targetApp = resolve(targetDir, appName);

  console.log(`\n2. Installing "${appName}" to ${targetApp}...`);
  if (opts.dryRun) {
    console.log(`  [dry-run] replace ${targetApp} with ${sourceApp}`);
  } else {
    if (existsSync(targetApp)) {
      rmSync(targetApp, { recursive: true, force: true });
    }
    runCmd('ditto', [sourceApp, targetApp]);
  }

  // Ensure local build has no quarantine flag and a valid signature if unsigned
  runCmd('xattr', ['-dr', 'com.apple.quarantine', targetApp], {
    dryRun: opts.dryRun,
    allowFail: true,
  });

  const configuredIdentity = tauriConf.bundle?.macOS?.signingIdentity;
  if (!configuredIdentity) {
    console.log('\n3. Applying local ad-hoc code signature with entitlements for seamless macOS launch...');
    const entitlementsPath = resolve(ROOT_DIR, 'src-tauri/Entitlements.plist');
    const signArgs = ['--force', '--deep', '--options', 'runtime'];
    if (existsSync(entitlementsPath)) {
      signArgs.push('--entitlements', entitlementsPath);
    }
    signArgs.push('--sign', '-', targetApp);
    runCmd('codesign', signArgs, {
      dryRun: opts.dryRun,
    });
  }

  console.log(`\nInstalled successfully: ${targetApp}`);
  if (opts.openAfter) {
    runCmd('open', [targetApp], { dryRun: opts.dryRun });
  }
}

function installWindows(tauriConf, opts) {
  const productName = tauriConf.productName || 'Guitarist Tools';
  if (!opts.skipBuild) {
    runTauriBuild('nsis', opts.dryRun, opts.skipSidecars, opts.nativeCpu);
  }

  const nsisInstaller = findNewestByExtension(resolve(BUNDLE_DIR, 'nsis'), '.exe');
  const msiInstaller = findNewestByExtension(resolve(BUNDLE_DIR, 'msi'), '.msi');
  const installer = nsisInstaller ?? msiInstaller;

  if (!opts.dryRun && !installer) {
    throw new Error(
      `No Windows installer (.exe or .msi) found under "${BUNDLE_DIR}". Re-run without --skip-build.`,
    );
  }

  console.log(`\n2. Launching Windows installer for "${productName}"...`);
  if (opts.dryRun) {
    console.log(`  [dry-run] launch ${installer ?? join(BUNDLE_DIR, 'nsis', `${productName}-setup.exe`)}`);
    return;
  }

  if (installer.toLowerCase().endsWith('.msi')) {
    runCmd('msiexec', ['/i', installer]);
  } else {
    runCmd(installer, []);
  }
  console.log(`\nInstaller finished: ${installer}`);
}

function installLinux(tauriConf, opts) {
  const productName = tauriConf.productName || 'Guitarist Tools';
  if (!opts.skipBuild) {
    runTauriBuild('appimage', opts.dryRun, opts.skipSidecars, opts.nativeCpu);
  }

  const appImage = findNewestByExtension(resolve(BUNDLE_DIR, 'appimage'), '.AppImage');
  if (!opts.dryRun && !appImage) {
    throw new Error(
      `No Linux .AppImage bundle found under "${resolve(BUNDLE_DIR, 'appimage')}". Re-run without --skip-build.`,
    );
  }

  const binDir = resolve(homedir(), '.local/bin');
  const appsDir = resolve(homedir(), '.local/share/applications');
  const iconsDir = resolve(homedir(), '.local/share/icons/hicolor/128x128/apps');
  const targetBin = resolve(binDir, 'guitarist-tools');
  const targetIcon = resolve(iconsDir, 'guitarist-tools.png');
  const desktopFile = resolve(appsDir, 'guitarist-tools.desktop');
  const sourceIcon = resolve(ROOT_DIR, 'src-tauri/icons/128x128.png');

  console.log(`\n2. Installing AppImage to ${targetBin} and registering desktop entry...`);
  if (opts.dryRun) {
    console.log(`  [dry-run] copy ${appImage ?? '<built>.AppImage'} -> ${targetBin}`);
    console.log(`  [dry-run] write ${desktopFile}`);
    return;
  }

  mkdirSync(binDir, { recursive: true });
  mkdirSync(appsDir, { recursive: true });
  mkdirSync(iconsDir, { recursive: true });

  copyFileSync(appImage, targetBin);
  chmodSync(targetBin, 0o755);
  if (existsSync(sourceIcon)) {
    copyFileSync(sourceIcon, targetIcon);
  }

  const desktopEntry = [
    '[Desktop Entry]',
    'Type=Application',
    `Name=${productName}`,
    'Comment=Guitar Practice Studio & Multi-Track Song Trainer',
    `Exec=${targetBin}`,
    'Icon=guitarist-tools',
    'Categories=AudioVideo;Audio;Music;Education;',
    'Terminal=false',
    '',
  ].join('\n');
  writeFileSync(desktopFile, desktopEntry, 'utf8');

  console.log(`\nInstalled successfully: ${targetBin}`);
  if (opts.openAfter) {
    spawnSync(targetBin, [], { detached: true, stdio: 'ignore' });
  }
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  const tauriConf = readTauriConfig();
  console.log(
    `Guitarist Tools Local Installer (${process.platform} / ${process.arch})${
      opts.dryRun ? ' [DRY RUN]' : ''
    }`,
  );

  if (process.platform === 'darwin') {
    installMacOS(tauriConf, opts);
  } else if (process.platform === 'win32') {
    installWindows(tauriConf, opts);
  } else if (process.platform === 'linux') {
    installLinux(tauriConf, opts);
  } else {
    throw new Error(`Unsupported platform: ${process.platform}`);
  }
}

try {
  main();
} catch (err) {
  console.error(`\nInstall failed: ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
}
