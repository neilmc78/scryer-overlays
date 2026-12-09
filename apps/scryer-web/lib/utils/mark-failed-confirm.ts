import type { DownloadQueueItem } from "../types/download-queue.ts";

/**
 * Whether deleting this download's data now would cut short a private
 * torrent's seeding obligation, which a private tracker may count as a
 * hit-and-run. Only a torrent known to be private and still seeding toward
 * its goal qualifies: an unknown privacy flag is not treated as private here,
 * so the warning never cries wolf.
 */
export function markFailedCutsPrivateSeeding(
  item: Pick<DownloadQueueItem, "isPrivate" | "seedingState">,
): boolean {
  return (
    item.isPrivate === true &&
    (item.seedingState === "SEEDING" || item.seedingState === "HELD_PRIVATE")
  );
}
