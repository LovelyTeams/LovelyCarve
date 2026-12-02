import { defineConfig, type Plugin } from 'vite';
import vue from '@vitejs/plugin-vue';
import { fileViewerRenderers } from '@file-viewer/vite-plugin';
import Module from 'node:module';
import { isAbsolute, relative, sep } from 'node:path';
import { fileURLToPath, URL } from 'node:url';
import pkg from './package.json' with { type: 'json' };

type ResolveFilename = (
  this: unknown,
  request: string,
  parent: { filename?: string | null } | undefined,
  isMain: boolean,
  options?: { paths?: string[] },
) => string;

// When `@file-viewer/vite-plugin` 3.1.2 builds alias and include settings in `config()`, every
// package lookup calls `require.resolve` for dozens of `preset-all` anchor packages without
// caching. Measurements found only 1,800 distinct resolutions among 279,000 calls. This adds
// startup time to Vite dev, build, and Vitest, about 25 seconds on older runtimes and about 0.5
// seconds on Bun 1.4.5. The hook is synchronous and `node_modules` cannot change during the call,
// so cache Node resolution results, including failures, for the hook's lifetime. The generated
// config stays the same. Remove this once upstream fixes the issue.
function withMemoizedConfigResolution(plugin: Plugin): Plugin {
  const { config } = plugin;
  const loader = Module as unknown as { _resolveFilename?: ResolveFilename };
  if (typeof config !== 'function' || typeof loader._resolveFilename !== 'function') return plugin;
  return {
    ...plugin,
    config(...args) {
      const original = loader._resolveFilename!;
      const cache = new Map<string, { value: string } | { error: unknown }>();
      loader._resolveFilename = function (request, parent, isMain, options) {
        const key = `${request}\0${parent?.filename ?? ''}\0${options?.paths?.join('\0') ?? ''}`;
        let entry = cache.get(key);
        if (!entry) {
          try {
            entry = { value: original.call(this, request, parent, isMain, options) };
          } catch (error) {
            entry = { error };
          }
          cache.set(key, entry);
        }
        if ('error' in entry) throw entry.error;
        return entry.value;
      };
      try {
        return config.apply(this, args);
      } finally {
        loader._resolveFilename = original;
      }
    },
  };
}

// The frontend uses `src/`, `public/`, and individual root files such as `index.html` and config
// files. The other top-level directories, including `src-tauri/target`, `plugins/target`, OpenCV
// sources, fixtures, and `.claude/worktrees`, contain about 440,000 files. Paths outside the root,
// such as config dependencies, are still watched.
const projectRoot = fileURLToPath(new URL('.', import.meta.url));
const frontendDirs = new Set(['src', 'public']);
function isOutsideFrontend(path: string): boolean {
  const relativePath = relative(projectRoot, path);
  if (relativePath.startsWith('..') || isAbsolute(relativePath)) return false;
  const [topLevel, ...rest] = relativePath.split(sep);
  return rest.length > 0 && !frontendDirs.has(topLevel);
}

// Tauri expects a fixed port; fail if the port is already in use.
export default defineConfig({
  plugins: [
    vue(),
    // Flyfish File Viewer (RichPreviewViewer): publish the worker / WASM / vendor
    // assets the library fetches from `/file-viewer/...` at runtime into dist/
    // (build only — see copyAssets below). `inject: false` keeps the plugin from
    // injecting the virtual renderer module into index.html — the full preset
    // is already baked into `@file-viewer/vue3-full` and its renderers lazy-
    // load per extension; injecting would pull them all into the eager bundle.
    withMemoizedConfigResolution(fileViewerRenderers({
      // Copy assets to `dist` only during a production build, in `closeBundle`. By default, the
      // plugin rewrites about 2,881 files on every dev startup in `configureServer`. The resulting
      // watch events increased measured Vite startup from about 5 seconds to about 170 seconds (see
      // git blame for this change). In development, `scripts/copy-file-viewer-assets.ts` populates
      // `public/file-viewer` once per version. `just dev` and `just dev-fe` already run it.
      copyAssets: { mode: 'build' },
      inject: false,
      preset: 'all',
      missingRenderer: 'warn',
    })),
  ],
  clearScreen: false,
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  define: {
    __APP_VERSION__: JSON.stringify(pkg.version),
    __APP_BUILD_DATE__: JSON.stringify(new Date().toISOString()),
  },
  server: {
    port: 14200,
    strictPort: true,
    host: '127.0.0.1',
    watch: {
      // Vite 8 bundles chokidar 3, which opens an `fs.watch` handle for every watched file and
      // directory on Windows. Watching the repository root took over seven minutes, opened about
      // 440,000 handles, and used 4 GB of memory. During that scan, the dev server was nearly
      // unresponsive and the Tauri window stayed blank.
      ignored: isOutsideFrontend,
    },
  },
  optimizeDeps: {
    // With no entries configured, the scanner treats every HTML file in the repository as an entry
    // point, excluding only `node_modules` and `dist`. It walks about 440,000 files and then scans
    // about 150 unrelated pages in OpenCV docs, Cargo build output, other worktrees, and elsewhere.
    // This app has one entry point, and the preview window uses the same page with `?view=`.
    entries: ['index.html'],
    // Vite 8's dependency scan runs in native Rolldown without JS logging and follows dynamic
    // imports through the whole graph. `@file-viewer/vue3-full` pulls in `preset-all` and about 40
    // renderers (pdfjs, three, mermaid, maplibre, docx, and others), a 36 MB subtree rescanned
    // without a cache at each startup. Excluding the entry externalizes it for the scan and skips
    // the subtree. Dev serves those modules as original ESM without prebundling, which affects the
    // first rich preview. Production builds do not use `optimizeDeps`.
    exclude: ['@file-viewer/vue3-full'],
    // The server starts listening as soon as scanning ends and continues dependency prebundling in
    // the background. Tauri's wait for `devUrl` can finish even on a cache miss.
    holdUntilCrawlEnd: false,
  },
  envPrefix: ['VITE_', 'TAURI_ENV_*'],
  build: {
    target: process.env.TAURI_ENV_PLATFORM === 'windows' ? 'chrome105' : 'safari13',
    // Vite 8 bundles Oxc. Esbuild is optional and may be absent on a clean install. Oxc preserves
    // MapLibre's BigInt literals, so map and SHP previews still require Safari 14 or later.
    minify: !process.env.TAURI_ENV_DEBUG ? 'oxc' : false,
    sourcemap: !!process.env.TAURI_ENV_DEBUG,
    // The rich-preview viewer (`@file-viewer/vue3-full`) is a lazy chunk that
    // the vite-plugin splits further into per-renderer chunks (pdfjs, three,
    // mermaid, …), fetched only when a user previews that file type — never in
    // the initial load path. Raise the size-warning ceiling above those
    // on-demand chunks so the warning stays meaningful for the eager bundle
    // instead of crying wolf.
    chunkSizeWarningLimit: 1400,
    rolldownOptions: {
      // The file-viewer plugin pins CodeMirror and every renderer into named
      // code-splitting groups, and rolldown by default also captures each
      // grouped module's dependencies. That pulled Vite's preload helper (used
      // by every `import()` in main.ts) into the 1.6 MB vendor-codemirror chunk,
      // and on the safari13 target the class-field helper into the PDF chunk,
      // so every window loaded and evaluated them at startup. Keep captures
      // shallow and give the tiny shared runtime helpers their own chunk; the
      // two companion options are what rolldown recommends when recursive
      // capture is off.
      preserveEntrySignatures: 'allow-extension',
      output: {
        strictExecutionOrder: true,
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [
            {
              name: 'app-runtime',
              test: (id: string) => id.startsWith('\0vite/') || /[\\/]@oxc-project[\\/]runtime[\\/]/.test(id),
              priority: 1000,
            },
          ],
        },
      },
    },
  },
});
