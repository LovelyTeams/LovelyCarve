import { sourceText, type Translator } from '../../../i18n/translate';
import type { DetectRoute, EvidencePlatform } from '../../../lib/ipc/autodetect';


// ── Display labels default to Chinese ──

export const PLATFORM_LABELS: Record<EvidencePlatform, string> = {
  android: 'Android',
  ios: 'iOS',
  windows: 'Windows',
  macos: 'macOS',
  linux: 'Linux',
  harmony: '鸿蒙 HarmonyOS',
  huaweihmos: '鸿蒙 HMOS',
  othermobile: '其他移动设备',
  drone: '无人机',
};

/** Platform names in display order, matching `EvidencePlatform::ALL`. */
export const EVIDENCE_PLATFORMS = Object.keys(PLATFORM_LABELS) as EvidencePlatform[];

export function platformLabel(platform: EvidencePlatform | null | undefined, tr: Translator = sourceText): string {
  if (!platform) return tr("未识别");
  return tr(PLATFORM_LABELS[platform] ?? platform);
}

export const ROUTE_LABELS: Record<DetectRoute, string> = {
  disk_image: '磁盘镜像路',
  archive: '归档/备份文件路',
  phone_image: '手机镜像路',
};

export function routeLabel(route: DetectRoute, tr: Translator = sourceText): string {
  return tr(ROUTE_LABELS[route] ?? route);
}

/**
 * Map `evidence.type` values to display text. Return backup enum values unchanged because they
 * identify the format.
 */
export function evidenceTypeLabel(evidenceType: string, tr: Translator = sourceText): string {
  switch (evidenceType) {
    case 'disk':
      return tr("磁盘镜像");
    case 'compressfile':
      return tr("归档 / 逻辑检材");
    case 'backup':
      return tr("备份文件");
    default:
      return evidenceType;
  }
}

/** Capitalize the first letter of a vendor keyword. */
export function manufactorLabel(manufactor: string | null | undefined): string | null {
  if (!manufactor) return null;
  if (manufactor.toLowerCase() === 'dji') return 'DJI';
  return manufactor.charAt(0).toUpperCase() + manufactor.slice(1);
}
