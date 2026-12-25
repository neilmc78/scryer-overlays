import { selectPosterVariantUrl } from "./poster-images.ts";

/** One edition of a movie that has several. */
export type TitleEdition = {
  /** Identifies the edition in its title; empty for files that name none. */
  key: string;
  name: string | null;
  mediaFileIds: string[];
};

/** One card of the poster grid: a title, or one edition of it. */
export type EditionCard<TTitle> = {
  /** Unique among the grid's cards. */
  id: string;
  title: TTitle;
  /** Null when the card stands for the whole title. */
  edition: TitleEdition | null;
};

export const EDITION_CARDS_STORAGE_KEY = "scryer:edition-cards";

export function readStoredEditionCards(): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  try {
    return window.localStorage.getItem(EDITION_CARDS_STORAGE_KEY) === "true";
  } catch {
    return false;
  }
}

export function writeStoredEditionCards(enabled: boolean) {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(EDITION_CARDS_STORAGE_KEY, String(enabled));
  } catch {
    // Ignore persistence failures.
  }
}

/**
 * The cards to show for `titles`, in their order. With `split` on, a title
 * with several editions gives one card per edition. A title's first card
 * keeps the title's own id, so what looks a title up in the grid finds it.
 */
export function editionCards<
  TTitle extends { id: string; editions?: TitleEdition[] | null },
>(titles: readonly TTitle[], split: boolean): EditionCard<TTitle>[] {
  return titles.flatMap((title): EditionCard<TTitle>[] => {
    const editions = split ? (title.editions ?? []) : [];
    if (editions.length < 2) {
      return [{ id: title.id, title, edition: null }];
    }
    return editions.map((edition, index) => ({
      id: index === 0 ? title.id : `${title.id}-${edition.key}`,
      title,
      edition,
    }));
  });
}

const PROXIED_MEDIA_IMAGE_RE = /\/images\/media\/[^/]+\/[^/]+$/;

/**
 * The poster of a card: the title's, or the one Scryer draws for the card's
 * edition. An address Scryer does not serve is left alone.
 */
export function editionCardPosterUrl(
  posterUrl: string | null | undefined,
  edition: TitleEdition | null,
): string | null | undefined {
  const url = selectPosterVariantUrl(posterUrl, "w250");
  if (!url || !edition) {
    return url;
  }
  const [path] = url.split(/[?#]/, 1);
  if (!PROXIED_MEDIA_IMAGE_RE.test(path)) {
    return url;
  }
  return `${path}?edition=${encodeURIComponent(edition.key)}`;
}

/** The part of a watch link that says which edition of a movie it opens. */
export type EditionPlaybackLink = {
  connectionId: string;
  /** Null or absent when the server keeps one item for the whole movie. */
  editionKey?: string | null;
};

/**
 * The watch links to offer while `editionKey`'s card is the open one. A server
 * that keeps an item per edition gives that edition's link; one that does not
 * have it still gives all of its links, as does any server while the movie is
 * open as a whole (`null`).
 */
export function playbackLinksForEdition<TLink extends EditionPlaybackLink>(
  links: readonly TLink[],
  editionKey: string | null,
): TLink[] {
  if (editionKey === null) {
    return [...links];
  }
  const withEdition = new Set(
    links
      .filter((link) => link.editionKey === editionKey)
      .map((link) => link.connectionId),
  );
  return links.filter(
    (link) =>
      !withEdition.has(link.connectionId) || link.editionKey === editionKey,
  );
}
