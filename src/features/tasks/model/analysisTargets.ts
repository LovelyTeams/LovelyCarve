// Analysis targets include detected operating systems (`os.linux`) and targets found by plugin
// detectors (`app.chrome`). Analyzers match targets against their declared types. Quick analysis
// runs against the selected system, targets found inside that system, and targets found across the
// evidence source.
import type { AnalysisTarget } from '../../../lib/ipc/tasks';

/** `os.linux` becomes `['os', 'linux']`. A target without a namespace returns null. */
function splitKind(kind: string): [string, string] | null {
  const dot = kind.indexOf('.');
  return dot > 0 ? [kind.slice(0, dot), kind.slice(dot + 1)] : null;
}

/**
 * Check whether an analyzer's declared target (`os.linux`, `os.*`, or `app.chrome`) matches a
 * target type.
 */
export function targetMatches(pattern: string, kind: string): boolean {
  if (pattern === 'evidence' || pattern === 'file') return pattern === kind;
  const wanted = splitKind(pattern);
  const actual = splitKind(kind);
  if (!wanted || !actual || wanted[0] !== actual[0]) return false;
  return wanted[1] === '*' || wanted[1] === actual[1];
}

/** Return the operating systems in detection order. */
export function systemTargets(targets: readonly AnalysisTarget[]): AnalysisTarget[] {
  return targets.filter(target => target.system !== undefined);
}

/**
 * With a system selected, quick analysis includes that system, targets found within it, and
 * targets found across the evidence source.
 */
export function contextTargets(targets: readonly AnalysisTarget[], systemId: string | null): AnalysisTarget[] {
  return targets.filter(target => target.system
    ? target.id === systemId
    : target.parent === null || target.parent === systemId);
}
