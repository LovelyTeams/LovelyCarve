// 插件包 IPC:列出、重启共享实例、检视与安装(.lcpkg)、卸载、读取说明。安装
// 分两步:先 `pluginInspect` 读出插件包是什么,再带上它报告的 SHA-256 调
// `pluginInstall`。分析器不直接调用,一律经任务调度(`tasks.ts`)运行。
import { invokeCmd } from './client';
import type { RecordColumn, RecordPropertyLayout } from './analysisResults';

export type PluginPermission = 'file_materialize' | 'network';
/** 共享实例(文件系统浏览)的状态。 */
export type PluginRuntimeState = 'configured' | 'starting' | 'running' | 'crashed';
/** Rust `AnalyzerScope`:一次运行看的是按 id 选定的一个目标(识别出的系统、探测器找到的目标)、
 *  整个检材,还是选中的文件。 */
export type AnalyzerScope = 'target' | 'evidence' | 'files';
/** Rust `TaskTrigger`:检材上线或事实发布时自动建任务,或只由用户发起。 */
export type AnalyzerTrigger = 'auto' | 'manually';

export interface PluginAnalyzerInfo {
  id: string;
  name: string;
  /** 声明的目标(`os.linux`、`os.*`、`app.chrome`、`evidence`、`file`)。 */
  target: string;
  scope: AnalyzerScope;
  category: string;
  trigger: AnalyzerTrigger;
  /** 产出的记录类型(不含画像事实)。 */
  emits: string[];
  provides: string[];
  requires: string[];
  /** 读取的记录类型或 `@特征`。 */
  reads: string[];
  /** 不可调度的原因:缺少产出方、字段不符或读取关系成环。 */
  unavailable: string | null;
}

/** Rust `RequiredPlugin`:分析器读取其记录的插件包,以及已安装的版本是否满足要求。 */
export interface RequiredPlugin {
  id: string;
  /** 版本要求(`>=1.2`)。 */
  version: string;
  installed: string | null;
  satisfied: boolean;
}

export interface PluginRecordTypeInfo {
  recordType: string;
  label: string;
  /** 记录类型的图标(插件库内的 SVG 文档)。 */
  icon: string | null;
  fields: RecordColumn[];
  properties?: RecordPropertyLayout | null;
}

/** 语言包:语言 → 键 → 译文(键如 `analyzer.users.name`、`record.linux.user`)。 */
export type PluginLocales = Record<string, Record<string, string>>;

export interface PluginPackageInfo {
  id: string;
  name: string;
  /** 插件图标:编译进插件库的 SVG 文档(来自 plugin.json)。 */
  icon: string;
  version: string;
  description: string | null;
  publisher: string | null;
  license: string | null;
  /** 插件包带 README.md(`pluginReadme`)。 */
  hasReadme: boolean;
  directory: string;
  /** 当前平台的库文件。 */
  library: string;
  libraryPresent: boolean;
  /** 用户安装(可卸载),不是随程序附带。 */
  removable: boolean;
  memoryLimit: number;
  fingerprint: string;
  state: PluginRuntimeState;
  error: string | null;
  permissions: PluginPermission[];
  /** 构建库所用的 SDK 版本(来自 plugin.json)。 */
  sdk: string;
  /** 包描述的哈希;每次握手都核对库报告的描述与它一致。 */
  schemaHash: string;
  analyzers: PluginAnalyzerInfo[];
  /** 分析器读取其记录的插件包。 */
  requires: RequiredPlugin[];
  /** 插件包调用的宿主服务(`sqlite@1`……)。 */
  services: string[];
  /** 插件包的探测器找到的目标类型。 */
  detectors: PluginDetectorInfo[];
  filesystems: string[];
  records: PluginRecordTypeInfo[];
  locales: PluginLocales;
}

/** 一个探测器:找到的目标类型与它在哪里找。 */
export interface PluginDetectorInfo {
  /** `app.chrome`。 */
  kind: string;
  /** `evidence`、`os.*`、`os.windows`。 */
  on: string;
}

/** 加载失败的插件包与原因。 */
export interface RejectedPluginPackage {
  directory: string;
  error: string;
}

export interface PluginListResponse {
  packages: PluginPackageInfo[];
  rejected: RejectedPluginPackage[];
  /** 用户安装的插件包所在目录。 */
  installDirectory: string | null;
}

export interface InstalledPluginPackage {
  pluginId: string;
  version: string;
  /** 被替换的旧版本。 */
  replaced: string | null;
}

/** Rust `PackageChange`:插件包相对已安装版本的变化。 */
export type PackageChange = 'new' | 'upgrade' | 'downgrade' | 'reinstall' | 'rebuild';

/** Rust `PackageRejection::reason`:插件包不能检视或安装的原因。 */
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
  /** 声明的目标(`os.linux`、`os.*`、`evidence`、`file`)。 */
  target: string;
  /** 产出的记录类型(不含画像事实)。 */
  emits: string[];
}

/** 检视出的插件包为何不能安装。 */
export interface InstallBlock {
  reason: PackageRejectionReason;
  message: string;
}

/** 插件包将安装什么(只读出,不运行其中任何代码)。 */
export interface PackageInspection {
  archive: string;
  /** 插件包文件的 SHA-256;安装时要求同一份字节。 */
  sha256: string;
  size: number;
  pluginId: string;
  name: string;
  /** 插件包 plugin.json 里的插件图标(SVG 文档)。 */
  icon: string | null;
  version: string;
  description: string | null;
  publisher: string | null;
  license: string | null;
  permissions: PluginPermission[];
  memoryLimit: number;
  analyzers: InspectedAnalyzer[];
  /** 分析器读取其记录的插件包;缺少时不妨碍安装,读取它的分析器暂不可用。 */
  requires: RequiredPlugin[];
  /** 插件包调用的宿主服务。 */
  services: string[];
  filesystems: string[];
  recordTypes: number;
  sdk: string | null;
  schemaHash: string | null;
  locales: PluginLocales;
  /** 当前平台的库文件(包内相对路径)。 */
  library: string;
  /** 库文件的 SHA-256;插件包没有当前平台的库时为 null。 */
  librarySha256: string | null;
  installed: { version: string; bundled: boolean; librarySha256: string | null } | null;
  change: PackageChange;
  blocked: InstallBlock | null;
}

/** 插件包的文件扩展名。 */
export const PLUGIN_PACKAGE_EXTENSION = 'lcpkg';

export function pluginList(): Promise<PluginListResponse> {
  return invokeCmd<PluginListResponse>('plugin_list');
}

export function pluginRestart(pluginId: string): Promise<void> {
  return invokeCmd<void>('plugin_restart', { pluginId });
}

/** 检视 `.lcpkg` 插件包:标识、声明、摘要与已安装版本的关系。 */
export function pluginInspect(archive: string): Promise<PackageInspection> {
  return invokeCmd<PackageInspection>('plugin_inspect', { archive });
}

/**
 * 安装检视过的 `.lcpkg`(`sha256` 取检视结果);库先在插件进程中通过启动校验,
 * 才替换已安装的同 ID 版本。内置插件不能替换。
 */
export function pluginInstall(archive: string, sha256: string): Promise<InstalledPluginPackage> {
  return invokeCmd<InstalledPluginPackage>('plugin_install', { archive, sha256 });
}

/** 插件包的 README.md;没有时为 null。 */
export function pluginReadme(pluginId: string): Promise<string | null> {
  return invokeCmd<string | null>('plugin_readme', { pluginId });
}

/** 卸载用户安装的插件包;已发布的分析结果保留在案件里。 */
export function pluginUninstall(pluginId: string): Promise<void> {
  return invokeCmd<void>('plugin_uninstall', { pluginId });
}
