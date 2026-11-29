// 分析目标:识别出的操作系统(`os.linux`)与插件探测器找到的目标(`app.chrome`)。
// 分析器按声明的目标类型匹配目标;快速分析在选中的系统上运行,连同在这个系统里
// 与在整个检材里找到的目标。
import type { AnalysisTarget } from '../../../lib/ipc/tasks';

/** `os.linux` → `['os', 'linux']`;不带命名空间的为 null。 */
function splitKind(kind: string): [string, string] | null {
  const dot = kind.indexOf('.');
  return dot > 0 ? [kind.slice(0, dot), kind.slice(dot + 1)] : null;
}

/** 分析器声明的目标(`os.linux`、`os.*`、`app.chrome`)是否匹配某类目标。 */
export function targetMatches(pattern: string, kind: string): boolean {
  if (pattern === 'evidence' || pattern === 'file') return pattern === kind;
  const wanted = splitKind(pattern);
  const actual = splitKind(kind);
  if (!wanted || !actual || wanted[0] !== actual[0]) return false;
  return wanted[1] === '*' || wanted[1] === actual[1];
}

/** 目标里的操作系统,保持识别顺序。 */
export function systemTargets(targets: readonly AnalysisTarget[]): AnalysisTarget[] {
  return targets.filter(target => target.system !== undefined);
}

/** 选中系统时快速分析面向的目标:这个系统、在它里面找到的目标,以及在整个检材里找到的目标。 */
export function contextTargets(targets: readonly AnalysisTarget[], systemId: string | null): AnalysisTarget[] {
  return targets.filter(target => target.system
    ? target.id === systemId
    : target.parent === null || target.parent === systemId);
}
