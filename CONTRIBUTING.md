# Contributing to guitarist.tools

Thank you for wanting to contribute to **guitarist.tools**! This guide explains our current contribution focus, the project's philosophy, architecture, coding practices, and how to set up a local development environment.

---

## Contribution Focus & Proposing Changes

Right now, our primary focus for contributions is **fixing bugs** and **polishing existing features**, including:

- Fixing bugs, edge cases, and regressions across the web and desktop apps.
- Polishing and completing existing workflows—for example, adding missing functionality for authoring tabs and making it more ergonomic to create and edit new tabs.
- Fixing performance issues, UI/audio jank, or memory leaks.

### Proposing New Features

**Please start a discussion on GitHub before implementing a new feature.** Unsolicited pull requests introducing net-new features may be closed if they don't align with the current roadmap or product direction. Opening a GitHub Discussion (or issue) first lets us align on scope, UX, and architecture before you invest time writing code.

---

## Project Philosophy

Every design and engineering decision in `guitarist.tools` follows five core principles:

1. **Local-First & Private by Default**
   - No user accounts, no cloud lock-in, no telemetry, and no mandatory API keys.
   - All practice history, routines, custom tabs, rigs, extracted stems, and optional local AI models live directly on the user's machine, with 1-click JSON export/import.

2. **Installable Out of the Box; Heavy AI Features Are Opt-In**
   - Core features (Practice Routines, Live Drills, Tab Builder, Tab Player with bundled NAM WASM captures, Rig Builder, Tuner, Statistics) must work immediately on a fresh install with **zero third-party dependencies**.
   - Optional local ML features (Songs Studio stem separation and Smart speech to text features) must never block app startup, must live in user-writable app data directories (never writing into read-only application bundles), and must disclose disk/RAM trade-offs upfront before downloading models.

3. **Musician-Grade Audio & Timing Precision**
   - Guitarists feel even a few milliseconds of latency or UI stutter.
   - Keep audio scheduling sample-accurate (Web Audio `AudioContext.currentTime` / AudioWorklet on Web; Rust `cpal` native audio engine with hardware latency compensation on Desktop).
   - Keep live UI updates zero-CLS (no layout shifts while playing, recording, or transcribing) and avoid 60 fps React re-renders of heavy DOM trees (memoize views like `TabSheetView` and `SyncedTabPreview` on discrete musical events such as bar/step transitions).

4. **Cross-Platform Parity (macOS, Windows, Linux & Web)**
   - Every desktop feature should degrade gracefully on the Web (`isTauriRuntime()` guards) and work cleanly across macOS, Windows, and Linux.
   - Never rely on POSIX-only shell syntax in npm scripts, always suppress console window flashing (`CREATE_NO_WINDOW`) on Windows subprocesses, and handle OS-specific binary discovery and error messages.

5. **Clean, Testable Architecture**
   - Pure music theory, DSP math, tab sync math, loop calculations, and routine planning belong in pure TypeScript/Rust/Python modules with deterministic unit tests—separate from React UI components.

---

## Architecture Overview

```text
guitarist.tools/
├── src/                        # React 19 + TypeScript + Vite 8 frontend
│   ├── audio/                  # Web Audio synths, AudioWorklets, pitch/onset DSP, local Whisper & Ollama clients
│   ├── components/             # Reusable UI organized by feature (builder/, session/, settings/, tabs/, tracks/, ui/)
│   ├── data/                   # Built-in song ladder, exercises, and presets
│   ├── domain/                 # Pure domain models & logic (music, CAGED, bending, legato, rhythm, tabs, widgets, backup)
│   ├── pages/                  # Route-level pages (Today, Builder, Session, Songs, Tabs, Rig, Tools, Statistics, Settings)
│   ├── state/                  # React context store, localStorage/Desktop JSON persistence, IndexedDB tab library
│   ├── styles/                 # Design tokens, layered CSS reset & theme system
│   └── tracks/                 # Songs Studio API client, beat map math, loop math, tab sync math, section math
├── src-tauri/                  # Tauri 2 + Rust native desktop backend
│   ├── src/
│   │   ├── audio/              # Native low-latency cpal audio engine, DSP onset/pitch detection, diagnostics
│   │   ├── ollama.rs           # Pure stdlib CORS-free local Ollama HTTP client & daemon manager
│   │   ├── recording.rs        # Native play-along video chunk streaming into OS Movies/Videos folder
│   │   ├── storage.rs          # Portable Desktop JSON document persistence & cross-platform file reveal
│   │   └── tracks.rs           # Python venv bootstrap, FFmpeg detection & uvicorn sidecar lifecycle
│   └── tracks-engine/          # Python FastAPI sidecar (stem separation, Beat This!, tab sync, faster-whisper STT)
│       ├── app/                # FastAPI routers, engines, media/artwork services, SQLite job store
│       └── tests/              # Pytest suite (FastAPI TestClient with dependency-injected fakes)
├── scripts/                    # Cross-platform Node helpers (run-tauri.mjs, install-app.mjs, release.mjs)
└── public/                     # Static assets, bundled .nam amp captures, cabinet IRs, 48 kHz DI samples, AudioWorklets
```

---

## Local Development Setup

### Prerequisites
- **Node.js 20+** and **npm** (required for all web & desktop work)
- **Rust stable toolchain** via [rustup](https://rustup.rs) (required for Tauri desktop builds)
  - **Linux desktop builds** also require Tauri's system libraries (`libwebkit2gtk-4.1-dev`, `libasound2-dev`, `libssl-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`) and the GStreamer runtime plugins (`gstreamer1.0-plugins-base`, `gstreamer1.0-plugins-good`, `gstreamer1.0-plugins-bad`, `gstreamer1.0-plugins-ugly`, `gstreamer1.0-libav`) used when bundling the AppImage.
- **Python 3.12** & **FFmpeg** *(optional — only needed if developing `src-tauri/tracks-engine`)*

### Running Locally

```bash
# Install frontend dependencies
npm install

# Run web app in dev mode (http://localhost:5179)
npm run dev

# Run native Desktop app in dev mode
npm run tauri:dev

# Build native Desktop installer for your current OS
npm run tauri:build
```

### Building the Linux AppImage on NixOS

`shell.nix` provides an FHS-backed environment so Tauri's normal AppImage
bundler sees the `/usr` layout its GTK plugin expects, even though Nix keeps
GTK, WebKit, and GStreamer in split store paths. The build command is the same
one CI uses:

```bash
nix-shell
npm run tauri:build -- --bundles appimage
```

Enter the shell first; `nix-shell --run` cannot be used because the shell hook
execs the FHS environment.

The result is written to
`src-tauri/target/release/bundle/appimage/Guitarist Tools_<version>_amd64.AppImage`.
Tauri bundles the GTK data, WebKit helpers, and a self-contained GStreamer
installation (core, base, good, plus H.264/AAC decoders), and
`scripts/prepare-linux-bundle.mjs` stages the host libraries that linuxdeploy
would otherwise treat as system dependencies. This includes the
`libzstd` fallback used by app-managed Python runtimes.

### Setting Up the Python Sidecar for Dev *(Optional)*

```bash
cd src-tauri/tracks-engine
python3.12 -m venv .venv
source .venv/bin/activate          # Windows: .venv\Scripts\activate
pip install -r requirements.txt
pip install pytest httpx
pytest -q
```

---

## Coding & UI Practices

### TypeScript & React
- **Strict typing:** Avoid `any`; narrow unknown errors and external payloads explicitly.
- **Keep components focused:** Extract pure calculations (e.g., beat map math, loop clamping, section matching, prompt parsing) into `src/domain/` or `src/tracks/` and cover them with Vitest tests.
- **Keep files and functions small:** Aim for functions under ~50 lines and files under ~350–400 lines; split out cohesive sub-components or hooks rather than growing god components.
- **No silent error swallowing:** Surface actionable, user-facing error messages (or log/return typed errors) rather than empty `catch {}` blocks unless intentionally ignoring non-critical cleanup.

### CSS & Layout
- **CSS Modules + `@layer components`:** Scope component styles in `*.module.css` wrapped in `@layer components { ... }` and consume semantic design tokens (`var(--surface-panel)`, `var(--text-primary)`, `var(--accent-primary)`, `var(--space-*)`, `var(--radius-*)`) from `src/styles/`.
- **Logical properties:** Prefer `inline-size`, `block-size`, `padding-inline`, `margin-block`, and `inset-inline-start` over physical `width`/`height`/`left`/`right`.
- **Zero Layout Shift (0 CLS):** Reserve fixed heights for dynamic status/error slots, live meters, and scrolling transcripts so live audio or speech updates never push content downward.
- **Accessibility:** Use native interactive elements (`<button>`, `<dialog>`, `role="switch"`), proper `aria-label` / `aria-live` attributes, keyboard shortcuts that respect focused form inputs, and `prefers-reduced-motion` guards on animations.

### Rust (`src-tauri/src/`)
- Prefer the Rust standard library (`std::net::TcpStream`, `std::process::Command`) over pulling heavy crate dependencies when a small, well-tested stdlib implementation suffices.
- Suppress Windows console windows (`CREATE_NO_WINDOW`) on every background `Command` invocation.
- Never write runtime artifacts (venvs, caches, `*.egg-info`, logs) inside `app.path().resource_dir()` — always write to `DesktopStorage`'s user data directory.
- Write unit tests (`#[cfg(test)]`) for pure parsers, DSP kernels, and path/storage logic.

### Python (`src-tauri/tracks-engine/`)
- Keep heavy ML imports (`torch`, `demucs`, `audio_separator`, `librosa`, `onnxruntime`, `faster_whisper`, `beat_this`) **lazy** inside engine methods or route handlers so the FastAPI app can boot cleanly in lightweight environments (such as Whisper-only STT setups).
- Use dependency injection via `Protocol` interfaces (`StemSeparator`, `BeatTracker`, `SpeechTranscriber`) so routes can be tested quickly and deterministically without loading real ML weights.
- Pass `creationflags=subprocess.CREATE_NO_WINDOW` on `sys.platform == "win32"` for every `subprocess.run` call.

---

## Testing & Verification Checklist

Before opening a pull request, run all applicable checks and ensure zero errors and zero warnings:

```bash
# 1. Frontend typecheck, unit tests, lint, and production build
npm run typecheck
npm test
npm run lint
npm run build

# 2. Rust desktop backend format, clippy, and unit tests
npm run rust:check
# (Equivalent to: cargo fmt --check, cargo clippy --all-targets -- -D warnings, cargo test)

# 3. Python sidecar tests (if touching src-tauri/tracks-engine)
cd src-tauri/tracks-engine && pytest -q
```

### Pull Request Guidelines
- For any new feature, link to the approved GitHub Discussion or issue where the design was agreed upon first.
- Keep PRs focused on a single bug fix, polish improvement, performance fix, or agreed-upon feature.
- Include unit tests for any new domain logic, DSP math, parser behavior, or API endpoint.
- For UI changes, attach before/after screenshots (or short clips) and confirm there are no layout shifts or keyboard-focus regressions.
- Never commit local runtime artifacts (`models_cache/`, `jobs.sqlite3`, `.venv/`, `dist/`, `target/`).
