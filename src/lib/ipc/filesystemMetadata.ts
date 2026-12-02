import { invokeCmd } from './client';
import type { ImageId } from './ids';



/**
 * A volume's original drive letter on the source Windows system (C:, D:, and so on).
 * `partition_id` corresponds to the directory tree root ID `part:N`.
 */
export interface DriveLetterAssignment {
  partition_id: number;
  /** For example, `"C:"`. Always includes the trailing colon. */
  drive_letter: string;
}

export interface DriveLetterReport {
  assignments: DriveLetterAssignment[];
  /**
   * True if multiple Windows installations report conflicting drive letters, as can happen after
   * reinstalling Windows or in a dual-boot setup.
   */
  ambiguous: boolean;
}

/**
 * Resolve original drive letters from the source system's `HKLM\SYSTEM\MountedDevices`. The
 * backend reads the SYSTEM hive (10–40 MiB) and matches entries to partitions in a blocking
 * operation. Returns empty assignments for non-Windows or locked evidence, or when MountedDevices
 * is absent.
 */
export function winDriveLetters(args: { imageId: ImageId }): Promise<DriveLetterReport> {
  return invokeCmd<DriveLetterReport>('win_drive_letters', args);
}
