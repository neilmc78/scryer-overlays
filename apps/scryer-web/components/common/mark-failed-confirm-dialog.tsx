import { TriangleAlert } from "lucide-react";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { useTranslate } from "@/lib/context/translate-context";
import type { DownloadQueueItem } from "@/lib/types";
import { markFailedCutsPrivateSeeding } from "@/lib/utils/mark-failed-confirm";

export type MarkFailedRequest = {
  item: DownloadQueueItem;
  /** True for "Blocklist and delete data": no replacement is searched for. */
  skipReacquire: boolean;
};

/**
 * Confirms a blocklist-and-delete action before it runs. Both variants delete
 * the download's data from its client, so neither runs on a single tap, and a
 * private torrent still seeding gets a plain warning.
 */
export function MarkFailedConfirmDialog({
  request,
  isBusy,
  idPrefix,
  onConfirm,
  onCancel,
}: {
  request: MarkFailedRequest | null;
  isBusy: boolean;
  idPrefix: string;
  onConfirm: () => Promise<void> | void;
  onCancel: () => void;
}) {
  const t = useTranslate();
  const skipReacquire = request?.skipReacquire ?? false;
  const cutsPrivateSeeding =
    request !== null && markFailedCutsPrivateSeeding(request.item);
  return (
    <ConfirmDialog
      open={request !== null}
      contentId={`${idPrefix}-mark-failed-dialog`}
      confirmButtonId={`${idPrefix}-mark-failed-confirm`}
      cancelButtonId={`${idPrefix}-mark-failed-cancel`}
      title={t(
        skipReacquire
          ? "queue.markFailedOnlyConfirmTitle"
          : "queue.markFailedSearchConfirmTitle",
      )}
      description={t(
        skipReacquire
          ? "queue.markFailedOnlyConfirmDescription"
          : "queue.markFailedSearchConfirmDescription",
      )}
      confirmLabel={t(
        skipReacquire ? "queue.markFailedOnly" : "queue.markFailedSearchAgain",
      )}
      cancelLabel={t("label.cancel")}
      isBusy={isBusy}
      onConfirm={onConfirm}
      onCancel={onCancel}
    >
      {cutsPrivateSeeding ? (
        <p className="flex items-start gap-2 rounded-md border border-[var(--scry-warning-border)] bg-[var(--scry-warning-bg)] px-3 py-2 text-sm text-[var(--scry-warning-text)]">
          <TriangleAlert
            className="mt-0.5 h-4 w-4 shrink-0"
            aria-hidden="true"
          />
          <span>{t("queue.markFailedPrivateSeedingWarning")}</span>
        </p>
      ) : null}
    </ConfirmDialog>
  );
}
