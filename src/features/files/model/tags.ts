


export const FILE_TAGS = ['重点', '可疑', '已排除'] as const;
export type FileTag = (typeof FILE_TAGS)[number];

/** Map tag labels to CSS-safe style suffixes. */
export const TAG_STYLE: Record<FileTag, 'crit' | 'warn' | 'ok'> = {
  重点: 'crit',
  可疑: 'warn',
  已排除: 'ok',
};
