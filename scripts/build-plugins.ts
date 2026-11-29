// Builds the plugin workspace (plugins/Cargo.toml): the lc-plugin-host loader,
// the shared executor of declarative packages (lovelycarve_declarative, which
// stays next to the loader) and every plugin library (a workspace member whose
// [lib] is a cdylib). Each library is then copied into its crate directory
// under the platform file name (linuxinfo → linuxinfo.dll / liblinuxinfo.so /
// liblinuxinfo.dylib), and `lc-plugin-host --describe` writes the package
// descriptor the plugin declares in code beside it as plugin.json. Every
// declarative package (a directory with package.toml: a workspace member or an
// example under one) gets the plugin.json `lc-plugin-host --declare` builds.
// Development discovery of the repository plugins/ directory, the release
// bundle and .lcpkg packages see the same package layout.
//
//   bun scripts/build-plugins.ts            # debug build
//   bun scripts/build-plugins.ts --release  # release build (bundles, packs)
//   bun scripts/build-plugins.ts --plugin linuxinfo # one library, keep an active host running
//
// Always build from the committed plugin lockfile.
import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import { globFiles } from './lib/files.ts';

function fail(message: string): never {
  console.error(`[build-plugins] ${message}`);
  process.exit(1);
}

type CrateManifest = { package?: { name?: unknown }; lib?: { name?: unknown; 'crate-type'?: unknown } };

/// The shared executor of declarative packages: a cdylib, but no plugin.
const EXECUTOR_PACKAGE = 'lovelycarve-declarative';

/// The plugin crates of the workspace: directory, Cargo package and library name.
async function pluginCrates(workspace: string): Promise<{ directory: string; packageName: string; library: string }[]> {
  const crates = [];
  for (const manifestFile of await globFiles('*/Cargo.toml', workspace)) {
    const manifest = Bun.TOML.parse(await Bun.file(join(workspace, manifestFile)).text()) as CrateManifest;
    const types = manifest.lib?.['crate-type'];
    if (!Array.isArray(types) || !types.includes('cdylib')) continue;
    if (manifest.package?.name === EXECUTOR_PACKAGE) continue;
    const library = manifest.lib?.name;
    const packageName = manifest.package?.name;
    if (typeof library !== 'string' || typeof packageName !== 'string') {
      fail(`${manifestFile}: a plugin crate needs a package name and [lib] name`);
    }
    crates.push({ directory: manifestFile.slice(0, -'/Cargo.toml'.length), packageName, library });
  }
  return crates;
}

const release = process.argv.includes('--release');
const workspace = join(import.meta.dir, '..', 'plugins');
if (!await Bun.file(join(workspace, 'Cargo.toml')).exists()) {
  fail('plugin submodule is missing; run just bootstrap or git submodule update --init --recursive');
}
const crates = await pluginCrates(workspace);
const cargoArgs = ['build', '--locked', '--manifest-path', join(workspace, 'Cargo.toml')];
const pluginIndex = process.argv.indexOf('--plugin');
const selected = pluginIndex === -1 ? null : process.argv[pluginIndex + 1];
if (selected !== null) {
  const crate = crates.find((candidate) => candidate.directory === selected);
  if (!selected || crate === undefined) fail('--plugin requires a plugin crate directory name');
  cargoArgs.push('--package', crate.packageName);
}
if (release) cargoArgs.push('--release');

const build = Bun.spawnSync(['cargo', ...cargoArgs], { stdio: ['inherit', 'inherit', 'inherit'] });
if (!build.success) process.exit(build.exitCode ?? 1);

const output = join(workspace, 'target', release ? 'release' : 'debug');
const [prefix, suffix] =
  process.platform === 'win32' ? ['', '.dll'] : process.platform === 'darwin' ? ['lib', '.dylib'] : ['lib', '.so'];
// A --plugin build leaves the loader alone (a running app may hold it open),
// so describing uses the one the last full build produced.
const loader = join(output, process.platform === 'win32' ? 'lc-plugin-host.exe' : 'lc-plugin-host');
if (!await Bun.file(loader).exists()) fail(`${loader} is missing; build the whole workspace once without --plugin`);

let staged = 0;
for (const crate of crates) {
  if (selected !== null && crate.directory !== selected) continue;
  const fileName = `${prefix}${crate.library}${suffix}`;
  const built = join(output, fileName);
  if (!await Bun.file(built).exists()) fail(`${built} was not built`);
  const library = join(workspace, crate.directory, fileName);
  await Bun.write(library, Bun.file(built));
  const described = Bun.spawnSync([loader, '--describe', '--library', library], { stderr: 'pipe' });
  if (!described.success) fail(`describing ${library} failed:\n${described.stderr.toString()}`);
  const descriptor = JSON.parse(described.stdout.toString()) as { id?: unknown; library?: unknown };
  if (typeof descriptor.id !== 'string' || descriptor.library !== crate.library) {
    fail(`${library} reported an unexpected descriptor`);
  }
  await Bun.write(join(workspace, crate.directory, 'plugin.json'), described.stdout);
  // Packages before SDK 0.4 kept the library's schemas in schema.json.
  await rm(join(workspace, crate.directory, 'schema.json'), { force: true });
  staged += 1;
}
let declared = 0;
if (selected === null) {
  const sources = [
    ...await globFiles('*/package.toml', workspace),
    ...await globFiles('*/examples/*/package.toml', workspace),
  ];
  for (const source of sources) {
    const directory = join(workspace, source.slice(0, -'/package.toml'.length));
    const described = Bun.spawnSync([loader, '--declare', directory], { stderr: 'pipe' });
    if (!described.success) fail(`building ${directory} failed:\n${described.stderr.toString()}`);
    const descriptor = JSON.parse(described.stdout.toString()) as { id?: unknown; library?: unknown };
    if (typeof descriptor.id !== 'string' || descriptor.library !== undefined) {
      fail(`${directory} built an unexpected descriptor`);
    }
    await Bun.write(join(directory, 'plugin.json'), described.stdout);
    declared += 1;
  }
}
console.log(`[build-plugins] staged ${staged} plugin packages and ${declared} declarative packages from ${output}`);
