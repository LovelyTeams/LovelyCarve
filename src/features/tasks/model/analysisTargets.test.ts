import { describe, expect, it } from 'vitest';

import type { AnalysisTarget } from '../../../lib/ipc/tasks';
import { contextTargets, systemTargets, targetMatches } from './analysisTargets';

function system(id: string, family: string): AnalysisTarget {
  return {
    kind: `os.${family}`,
    id,
    label: id,
    parent: null,
    root: '',
    system: { id, family, product: family, version: null, label: id, root: 'part:2', mounts: [] },
  };
}

function found(id: string, kind: string, parent: string | null): AnalysisTarget {
  return { kind, id, label: id, parent, root: 'Users/alice/Default', detector: 'org.test' };
}

describe('targetMatches', () => {
  it('matches one kind, a whole namespace, the evidence and files', () => {
    expect(targetMatches('os.linux', 'os.linux')).toBe(true);
    expect(targetMatches('os.linux', 'os.windows')).toBe(false);
    expect(targetMatches('os.*', 'os.ios')).toBe(true);
    expect(targetMatches('os.*', 'app.chrome')).toBe(false);
    expect(targetMatches('app.chrome', 'app.chrome')).toBe(true);
    expect(targetMatches('evidence', 'evidence')).toBe(true);
    expect(targetMatches('evidence', 'os.linux')).toBe(false);
    expect(targetMatches('file', 'file')).toBe(true);
    expect(targetMatches('linux', 'os.linux')).toBe(false);
  });
});

describe('contextTargets', () => {
  const targets = [
    system('windows@part:2', 'windows'),
    system('linux@part:5', 'linux'),
    found('app.chrome@part:2/Users/alice/Default', 'app.chrome', 'windows@part:2'),
    found('app.chrome@part:5/home/kali/.config/google-chrome/Default', 'app.chrome', 'linux@part:5'),
    found('app.backup@part:7/backups/iphone', 'app.backup', null),
  ];

  it('lists the systems in order', () => {
    expect(systemTargets(targets).map((target) => target.id)).toEqual(['windows@part:2', 'linux@part:5']);
  });

  it('reaches the selected system, what was found in it and what was found in the whole evidence', () => {
    expect(contextTargets(targets, 'windows@part:2').map((target) => target.id)).toEqual([
      'windows@part:2',
      'app.chrome@part:2/Users/alice/Default',
      'app.backup@part:7/backups/iphone',
    ]);
    expect(contextTargets(targets, null).map((target) => target.id)).toEqual(['app.backup@part:7/backups/iphone']);
  });
});
