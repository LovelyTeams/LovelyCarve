// Packs every workspace plugin, as `just build-plugins --release` staged it,
// into an installable .lcpkg for this platform: a ZIP with the package
// directory at its root (plugin.json, the library, locales/), the plugin's
// guide as README.md, the license texts, the build provenance (build.json)
// and SHA256SUMS.txt.
//
// An archive is named <id>-<version>-<platform>.lcpkg, where <platform> is
// <os>-<arch> as the plugin market derives it from the library: the OS from
// the library's file name, the architecture from its header (see
// lib/plugin-package.ts), so an emulated Bun still names a native build.
// Archives land in dist-pack/plugins/, the directory `just market-index`
// reads by default; packing a version again replaces its archive.
//
//   bun scripts/pack-plugins.ts
import { rename, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { globFiles } from './lib/files.ts';
import { type Bytes, platformOf, zipArchive } from './lib/plugin-package.ts';
import { libraryFileName, PLUGIN_WORKSPACE, type PluginCrate, pluginCrates } from './lib/plugin-workspace.ts';

function fail(message: string): never {
  console.error(`[pack-plugins] ${message}`);
  process.exit(1);
}

const root = join(import.meta.dir, '..');
const output = join(root, 'dist-pack', 'plugins');
/**
 * Plugin crate directory → the guide packed as its README.md. Guides, the
 * license texts and locales are packed byte for byte; .gitattributes checks
 * them out with LF everywhere, so give a new guide `text eol=lf` there too.
 */
const GUIDES: Record<string, string> = {
  linuxinfo: 'docs/LINUXINFO.md',
  iosactivity: 'docs/IOS_PLUGINS.md',
  iosapps: 'docs/IOS_PLUGINS.md',
  ioscomms: 'docs/IOS_PLUGINS.md',
  iosdevice: 'docs/IOS_PLUGINS.md',
  iosfiles: 'docs/IOS_PLUGINS.md',
  ioslife: 'docs/IOS_PLUGINS.md',
  ioslocation: 'docs/IOS_PLUGINS.md',
  ioslogs: 'docs/IOS_PLUGINS.md',
  iosphotos: 'docs/IOS_PLUGINS.md',
  iosweb: 'docs/IOS_PLUGINS.md',
};
const BUILT = 'Run just build-plugins --release.';
const encoder = new TextEncoder();

function git(...args: string[]): string {
  const result = Bun.spawnSync(['git', '-C', root, ...args], { stderr: 'pipe' });
  if (!result.success) throw new Error(`git ${args.join(' ')} failed:\n${result.stderr.toString()}`);
  return result.stdout.toString();
}

async function read(path: string, hint = ''): Promise<Bytes> {
  const file = Bun.file(path);
  if (!await file.exists()) throw new Error(`${path} is missing.${hint && ` ${hint}`}`);
  return file.bytes();
}

/** The provenance every package of this run records. */
type Source = { sourceCommit: string; sourceDirty: boolean; builtAt: Date };

/** Packs `crate` and returns the archive's path. */
async function pack(crate: PluginCrate, source: Source): Promise<string> {
  const directory = join(PLUGIN_WORKSPACE, crate.directory);
  const guide = GUIDES[crate.directory];
  if (guide === undefined) throw new Error(`${crate.directory} has no guide; name it in GUIDES of scripts/pack-plugins.ts`);
  // The descriptor the build exported from the library (lc-plugin-host --describe).
  const descriptorBytes = await read(join(directory, 'plugin.json'), BUILT);
  const descriptor = JSON.parse(new TextDecoder().decode(descriptorBytes)) as Record<string, unknown>;
  const { id, version, format, sdk } = descriptor;
  if (typeof id !== 'string' || typeof version !== 'string' || typeof sdk !== 'string' || typeof format !== 'number') {
    throw new Error(`${directory}/plugin.json lacks id, version, format or sdk. ${BUILT}`);
  }
  if (descriptor.library !== crate.library) {
    throw new Error(`${directory}/plugin.json does not name the library ${crate.library}. ${BUILT}`);
  }
  const libraryName = libraryFileName(crate.library);
  const library = await read(join(directory, libraryName), BUILT);
  const platform = platformOf(libraryName, library);

  const entries = new Map<string, Bytes>([
    ['plugin.json', descriptorBytes],
    [libraryName, library],
    ['README.md', await read(join(root, guide))],
    ['LICENSE', await read(join(root, 'LICENSE'))],
    ['THIRD_PARTY_NOTICES.md', await read(join(root, 'THIRD_PARTY_NOTICES.md'))],
  ]);
  for (const locale of await globFiles('locales/**/*', directory)) {
    entries.set(locale, await Bun.file(join(directory, locale)).bytes());
  }
  const { sourceCommit, sourceDirty, builtAt } = source;
  const provenance = { plugin: id, version, platform, format, sdk, sourceCommit, sourceDirty, builtAt: builtAt.toISOString() };
  entries.set('build.json', encoder.encode(`${JSON.stringify(provenance, null, 2)}\n`));
  const byPath = (left: [string, Bytes], right: [string, Bytes]) => (left[0] < right[0] ? -1 : left[0] > right[0] ? 1 : 0);
  const sums = [...entries]
    .sort(byPath)
    .map(([path, bytes]) => `${new Bun.CryptoHasher('sha256').update(bytes).digest('hex')}  ${path}\n`);
  entries.set('SHA256SUMS.txt', encoder.encode(sums.join('')));

  const archive = join(output, `${id}-${version}-${platform}.lcpkg`);
  // Written beside the archive and renamed over it, so a failed pack never
  // leaves a truncated .lcpkg for the market index to read.
  const temporary = `${archive}.${crypto.randomUUID()}.tmp`;
  try {
    await Bun.write(temporary, zipArchive([...entries].sort(byPath), builtAt));
    await rename(temporary, archive);
  } catch (error) {
    await rm(temporary, { force: true }).catch((cleanup: Error) => {
      console.error(`[pack-plugins] ${temporary} was not removed: ${cleanup.message}`);
    });
    throw error;
  }
  return archive;
}

try {
  const crates = await pluginCrates(PLUGIN_WORKSPACE);
  if (crates.length === 0) throw new Error(`${PLUGIN_WORKSPACE} has no plugin crate`);
  const source = {
    sourceCommit: git('rev-parse', 'HEAD').trim(),
    sourceDirty: git('status', '--porcelain', '--untracked-files=normal').trim() !== '',
    builtAt: new Date(),
  };
  for (const crate of crates) console.log(await pack(crate, source));
} catch (error) {
  fail(error instanceof Error ? error.message : String(error));
}
