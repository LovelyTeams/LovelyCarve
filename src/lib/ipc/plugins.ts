// Plugin package IPC for listing, inspecting, installing, and uninstalling .lcpkg packages and
// reading their documentation. Installation first calls `pluginInspect` to read the package, then
// passes the reported SHA-256 to `pluginInstall`. Analyzers always run through task scheduling
// (`tasks.ts`).
import { invokeCmd } from './client';
import type { RecordColumn, RecordPropertyLayout } from './analysisResults';

export type PluginPermission = 'file_materialize' | 'network';
/**
 * Rust `AnalyzerScope`. A run can inspect a target selected by ID (a detected system or a target
 * reported by a detector), the whole evidence source, or the selected file.
 */
export type AnalyzerScope = 'target' | 'evidence' | 'files';
/**
 * Rust `TaskTrigger`. Create tasks automatically when evidence comes online or facts are
 * published, or create tasks only on user request.
 */
export type AnalyzerTrigger = 'auto' | 'manually';

export interface PluginAnalyzerInfo {
  id: string;
  name: string;
  /** Declared targets (`os.linux`, `os.*`, `app.chrome`, `evidence`, and `file`). */
  target: string;
  scope: AnalyzerScope;
  category: string;
  trigger: AnalyzerTrigger;
  /** Produced record types, excluding profile facts. */
  emits: string[];
  provides: string[];
  requires: string[];
  /** Record types or `@traits` the analyzer reads. */
  reads: string[];
  /**
   * Reason scheduling is unavailable: missing producer, field mismatch, or a circular read
   * dependency.
   */
  unavailable: string | null;
}

/**
 * Rust `RequiredPlugin`. A package whose records the analyzer reads, with an indication of whether
 * the installed version meets the requirement.
 */
export interface RequiredPlugin {
  id: string;
  /** Version requirement (`>=1.2`). */
  version: string;
  installed: string | null;
  satisfied: boolean;
}

export interface PluginRecordTypeInfo {
  recordType: string;
  label: string;
  /** Record type icon, an SVG document included in the plugin library. */
  icon: string | null;
  fields: RecordColumn[];
  properties?: RecordPropertyLayout | null;
}

/**
 * Translations keyed by language and then by resource key, such as `analyzer.users.name` or
 * `record.linux.user`.
 */
export type PluginLocales = Record<string, Record<string, string>>;

export interface PluginPackageInfo {
  id: string;
  name: string;
  /** Plugin icon from plugin.json, compiled into the plugin library as an SVG document. */
  icon: string;
  version: string;
  description: string | null;
  publisher: string | null;
  license: string | null;
  /** The package includes README.md, accessible via `pluginReadme`. */
  hasReadme: boolean;
  directory: string;
  /** Library file for the current platform. */
  library: string;
  libraryPresent: boolean;
  /** User-installed and removable. Bundled plugins do not have this flag. */
  removable: boolean;
  memoryLimit: number;
  fingerprint: string;
  permissions: PluginPermission[];
  /** SDK version used to build the library, from plugin.json. */
  sdk: string;
  /**
   * Hash of the package descriptor. Each handshake checks that the descriptor reported by the
   * library matches it.
   */
  schemaHash: string;
  analyzers: PluginAnalyzerInfo[];
  /** Plugin packages whose records the analyzer reads. */
  requires: RequiredPlugin[];
  /** Host services called by this package, such as `sqlite@1`. */
  services: string[];
  /** Target types recognized by the package's detectors. */
  detectors: PluginDetectorInfo[];
  records: PluginRecordTypeInfo[];
  locales: PluginLocales;
}

/** A detector's target type and where it looks for that target. */
export interface PluginDetectorInfo {
  /** `app.chrome`。 */
  kind: string;
  /** `evidence`、`os.*`、`os.windows`。 */
  on: string;
}

/** Plugin packages that failed to load, with their failure reasons. */
export interface RejectedPluginPackage {
  directory: string;
  error: string;
}

export interface PluginListResponse {
  packages: PluginPackageInfo[];
  rejected: RejectedPluginPackage[];
  /** Directory holding user-installed plugin packages. */
  installDirectory: string | null;
}

export interface InstalledPluginPackage {
  pluginId: string;
  version: string;
  /** Previous version replaced by this change. */
  replaced: string | null;
}

/** Rust `PackageChange`. How the package differs from the installed version. */
export type PackageChange = 'new' | 'upgrade' | 'downgrade' | 'reinstall' | 'rebuild';

/** Rust `PackageRejection::reason`. Why the package could not be inspected or installed. */
export type PackageRejectionReason =
  | 'noInstallRoot'
  | 'invalidArchive'
  | 'invalidPackage'
  | 'noLibrary'
  | 'bundled'
  | 'changed'
  | 'libraryRejected'
  | 'inUse';

export interface InspectedAnalyzer {
  id: string;
  name: string;
  scope: AnalyzerScope;
  /** Declared targets (`os.linux`, `os.*`, `evidence`, and `file`). */
  target: string;
  /** Produced record types, excluding profile facts. */
  emits: string[];
}

/** Why the inspected package is ineligible for installation. */
export interface InstallBlock {
  reason: PackageRejectionReason;
  message: string;
}

/** What the plugin package would install, read without executing package code. */
export interface PackageInspection {
  archive: string;
  /** SHA-256 of the package file. Installation requires byte-for-byte identity. */
  sha256: string;
  size: number;
  pluginId: string;
  name: string;
  /** Plugin icon from the package's plugin.json, as an SVG document. */
  icon: string | null;
  version: string;
  description: string | null;
  publisher: string | null;
  license: string | null;
  permissions: PluginPermission[];
  memoryLimit: number;
  analyzers: InspectedAnalyzer[];
  /**
   * Packages whose records the analyzer reads. Missing dependencies allow installation, but
   * dependent analyzers remain unavailable.
   */
  requires: RequiredPlugin[];
  /** Host services called by the plugin package. */
  services: string[];
  recordTypes: number;
  sdk: string | null;
  schemaHash: string | null;
  locales: PluginLocales;
  /** Library file for this platform, as a path relative to the package. */
  library: string;
  /** SHA-256 of the library file. Null when the package lacks a library for this platform. */
  librarySha256: string | null;
  installed: { version: string; bundled: boolean; librarySha256: string | null } | null;
  change: PackageChange;
  blocked: InstallBlock | null;
}

/** Plugin package file extension. */
export const PLUGIN_PACKAGE_EXTENSION = 'lcpkg';

export function pluginList(): Promise<PluginListResponse> {
  return invokeCmd<PluginListResponse>('plugin_list');
}

/**
 * Inspect an `.lcpkg` package to read its identity, declarations, digest, and relationship to the
 * installed version.
 */
export function pluginInspect(archive: string): Promise<PackageInspection> {
  return invokeCmd<PackageInspection>('plugin_inspect', { archive });
}

/**
 * Install an inspected `.lcpkg` using the reported `sha256`. The library must pass startup
 * validation in the plugin process before replacing an installed version with the same ID. Bundled
 * plugins cannot be replaced.
 */
export function pluginInstall(archive: string, sha256: string): Promise<InstalledPluginPackage> {
  return invokeCmd<InstalledPluginPackage>('plugin_install', { archive, sha256 });
}

/** The plugin package's README.md, or null if absent. */
export function pluginReadme(pluginId: string): Promise<string | null> {
  return invokeCmd<string | null>('plugin_readme', { pluginId });
}

/**
 * Uninstall a user-installed plugin package. Published analysis results remain in the case.
 */
export function pluginUninstall(pluginId: string): Promise<void> {
  return invokeCmd<void>('plugin_uninstall', { pluginId });
}
