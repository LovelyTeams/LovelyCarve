// Plugin marketplace IPC for listing plugins in the official index, downloading and inspecting a
// version, and releasing a download. The marketplace reads only the official index on the plugin
// release page. Install the download via `pluginInstall` in `plugins.ts`, then call
// `pluginMarketRelease` after installation or cancellation.
import { invokeCmd } from './client';
import type { PackageInspection, PluginLocales, PluginPermission } from './plugins';

/** Rust `MarketStatus`. Status of a listed plugin relative to the installed version. */
export type MarketStatus =
  | 'notInstalled'
  | 'installed'
  | 'updateAvailable'
  | 'installedNewer'
  | 'bundled'
  | 'unavailable';

/** Rust `MarketError::reason`, including plugin package rejection reasons. */
export type MarketErrorReason =
  | 'invalidSource'
  | 'fetchFailed'
  | 'invalidIndex'
  | 'unknownPackage'
  | 'unknownVersion'
  | 'unavailable'
  | 'downloadFailed'
  | 'integrity'
  | 'mismatch';

export interface MarketVersion {
  version: string;
  /** RFC 3339。 */
  published: string;
  permissions: PluginPermission[];
  prerelease: boolean;
  /** Plugin package for this platform. Null when the version has no package for it. */
  size: number | null;
  sha256: string | null;
}

export interface MarketPackage {
  id: string;
  name: string;
  description: string | null;
  publisher: string | null;
  license: string | null;
  /** Translations for `plugin.name` and `plugin.description`. */
  locales: PluginLocales;
  /**
   * Version selected for installation: the newest installable stable release for this platform,
   * falling back to the newest prerelease.
   */
  latest: string | null;
  installed: string | null;
  status: MarketStatus;
  /** Newest versions first. */
  versions: MarketVersion[];
}

export interface MarketCatalog {
  /** Index read by the marketplace, identified by the official index address. */
  source: string;
  title: string;
  description: string | null;
  fetchedAt: string;
  /** Local platform (`<os>-<arch>`). */
  platform: string;
  packages: MarketPackage[];
}

export interface MarketDownload {
  source: string;
  archive: string;
  sha256: string;
  inspection: PackageInspection;
}

/** Plugin list from the official index. `refresh` reads the index again. */
export function pluginMarketList(refresh = false): Promise<MarketCatalog> {
  return invokeCmd<MarketCatalog>('plugin_market_list', { refresh });
}

/**
 * Download the package for this platform from the official index, verify its size and SHA-256
 * against the index, and inspect it.
 */
export function pluginMarketDownload(pluginId: string, version: string): Promise<MarketDownload> {
  return invokeCmd<MarketDownload>('plugin_market_download', { pluginId, version });
}

/** Delete a download after installation or cancellation. */
export function pluginMarketRelease(sha256: string): Promise<void> {
  return invokeCmd<void>('plugin_market_release', { sha256 });
}
