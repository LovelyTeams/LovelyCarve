// Populate `public/file-viewer` with the Flyfish File Viewer runtime assets.
//
// By default, the File Viewer Vite plugin rewrites about 2,881 files (160 MB) in `configureServer`
// on every dev startup. Thousands of watcher events increased measured startup time from about 5
// seconds to 170 seconds. `vite.config.ts` uses `mode: 'build'` so the plugin still copies assets
// into `dist` for production. This script runs before `just dev` or `just dev-fe` and checks the
// file-viewer-copy-assets package version.
// - If `public/file-viewer` is missing or the version stamp differs, copy all assets and write the
//   stamp.
// - If the stamp matches, exit in milliseconds. Upgrading `@file-viewer/*` invalidates the stamp,
//   so the next dev startup syncs the assets again.
import { cp, rm } from 'node:fs/promises';
import { dirname, join } from 'node:path';

const projectRoot = join(import.meta.dir, '..');
const targetRoot = join(projectRoot, 'public', 'file-viewer');
const stamp = Bun.file(join(targetRoot, '.lc-assets-version'));

const packageJsonPath = Bun.resolveSync('file-viewer-copy-assets/package.json', projectRoot);
const sourceRoot = join(dirname(packageJsonPath), 'viewer');
const { version } = await Bun.file(packageJsonPath).json() as { version: string };

if (!await Bun.file(join(sourceRoot, 'flyfish-viewer-manifest.json')).exists()) {
  console.error(`[file-viewer-assets] 未找到资产源 ${sourceRoot},请先 bun install`);
  process.exit(1);
}

// Skip the copy if the version matches. Copy again if the stamp is missing or corrupt.
if ((await stamp.text().catch(() => null))?.trim() === version) process.exit(0);

const started = performance.now();
await rm(targetRoot, { recursive: true, force: true });
await cp(sourceRoot, targetRoot, { recursive: true });
await Bun.write(stamp, version);
console.log(`[file-viewer-assets] 已同步 file-viewer-copy-assets@${version} → public/file-viewer (${Math.round(performance.now() - started)}ms)`);
