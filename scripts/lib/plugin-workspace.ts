// The plugin workspace (plugins/Cargo.toml): which members are plugin
// libraries, and the file name a library has on this platform.
// scripts/build-plugins.ts builds and stages them; scripts/pack-plugins.ts
// packs what it staged.
import { join } from 'node:path';
import { globFiles } from './files.ts';

/** A workspace member whose [lib] is a cdylib plugin: directory, Cargo package and library name. */
export type PluginCrate = { directory: string; packageName: string; library: string };

type CrateManifest = { package?: { name?: unknown }; lib?: { name?: unknown; 'crate-type'?: unknown } };

/** The shared executor of declarative packages: a cdylib, but no plugin. */
const EXECUTOR_PACKAGE = 'lovelycarve-declarative';

/** The repository's plugin workspace (the plugins submodule). */
export const PLUGIN_WORKSPACE = join(import.meta.dir, '..', '..', 'plugins');

/** The plugin crates of `workspace`; throws for a plugin crate without a package or [lib] name. */
export async function pluginCrates(workspace: string): Promise<PluginCrate[]> {
  const crates = [];
  for (const manifestFile of await globFiles('*/Cargo.toml', workspace)) {
    const manifest = Bun.TOML.parse(await Bun.file(join(workspace, manifestFile)).text()) as CrateManifest;
    const types = manifest.lib?.['crate-type'];
    if (!Array.isArray(types) || !types.includes('cdylib')) continue;
    if (manifest.package?.name === EXECUTOR_PACKAGE) continue;
    const library = manifest.lib?.name;
    const packageName = manifest.package?.name;
    if (typeof library !== 'string' || typeof packageName !== 'string') {
      throw new Error(`${manifestFile}: a plugin crate needs a package name and [lib] name`);
    }
    crates.push({ directory: manifestFile.slice(0, -'/Cargo.toml'.length), packageName, library });
  }
  return crates;
}

/** `library` as this platform names the dynamic library: linuxinfo → linuxinfo.dll / liblinuxinfo.so / liblinuxinfo.dylib. */
export function libraryFileName(library: string): string {
  const [prefix, suffix] =
    process.platform === 'win32' ? ['', '.dll'] : process.platform === 'darwin' ? ['lib', '.dylib'] : ['lib', '.so'];
  return `${prefix}${library}${suffix}`;
}
