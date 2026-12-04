import { homedir } from 'node:os';
import { delimiter, resolve } from 'node:path';

/**
 * Builds a cross-platform child-process environment with `~/.cargo/bin` on PATH.
 *
 * When `GUITARIST_NATIVE_CPU=1` is set outside CI and `RUSTFLAGS` is not already
 * customized, enables `-C target-cpu=native` for local machine-optimized builds
 * without affecting portable release binaries built from `.cargo/config.toml`.
 */
export function withCargoEnv(extraEnv = {}) {
  const cargoBin = resolve(homedir(), '.cargo', 'bin');
  const currentPath = process.env.PATH ?? '';
  const env = {
    ...process.env,
    ...extraEnv,
    PATH: currentPath.includes(cargoBin) ? currentPath : `${cargoBin}${delimiter}${currentPath}`,
  };

  if (env.GUITARIST_NATIVE_CPU === '1' && !env.CI && !env.RUSTFLAGS) {
    env.RUSTFLAGS = '-C target-cpu=native';
  }

  return env;
}
