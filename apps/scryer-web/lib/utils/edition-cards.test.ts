import assert from "node:assert/strict";
import test from "node:test";
import {
  editionCardPosterUrl,
  editionCards,
  playbackLinksForEdition,
  type TitleEdition,
} from "./edition-cards.ts";

const edition = (key: string, name: string | null): TitleEdition => ({
  key,
  name,
  mediaFileIds: [`file-${key || "plain"}`],
});
const plain = { id: "heat", editions: [] };
const split = {
  id: "blade-runner",
  editions: [
    edition("", null),
    edition("final_cut", "Final Cut"),
    edition("workprint", "Workprint"),
  ],
};

test("every title is one card while editions are not split", () => {
  assert.deepEqual(
    editionCards([plain, split], false).map((card) => [card.id, card.edition]),
    [
      ["heat", null],
      ["blade-runner", null],
    ],
  );
});

test("a title with several editions gives one card each, in place", () => {
  const cards = editionCards([plain, split, { id: "alien" }], true);
  assert.deepEqual(
    cards.map((card) => [card.title.id, card.edition?.key ?? null]),
    [
      ["heat", null],
      ["blade-runner", ""],
      ["blade-runner", "final_cut"],
      ["blade-runner", "workprint"],
      ["alien", null],
    ],
  );
  assert.equal(cards[1].id, "blade-runner");
  assert.equal(new Set(cards.map((card) => card.id)).size, cards.length);
});

test("an edition card asks for its own poster", () => {
  const url = "/base/images/media/token/w500";
  assert.equal(
    editionCardPosterUrl(url, null),
    "/base/images/media/token/w250",
  );
  assert.equal(
    editionCardPosterUrl(url, edition("final_cut", "Final Cut")),
    "/base/images/media/token/w250?edition=final_cut",
  );
  // Files that name no edition are asked for too.
  assert.equal(
    editionCardPosterUrl(url, edition("", null)),
    "/base/images/media/token/w250?edition=",
  );
  const elsewhere = "https://image.example.test/poster.jpg";
  assert.equal(
    editionCardPosterUrl(elsewhere, edition("final_cut", "Final Cut")),
    elsewhere,
  );
  assert.equal(editionCardPosterUrl(null, edition("a", "A")), null);
});

test("an open edition is watched as that edition", () => {
  const plex = (editionKey: string) => ({ connectionId: "plex", editionKey });
  const silo = { connectionId: "silo", editionKey: null };
  const links = [plex(""), plex("final_cut"), plex("workprint"), silo];

  // The movie as a whole offers every edition.
  assert.deepEqual(playbackLinksForEdition(links, null), links);
  assert.deepEqual(playbackLinksForEdition(links, "final_cut"), [
    plex("final_cut"),
    silo,
  ]);
  // The files that name no edition are one of its own.
  assert.deepEqual(playbackLinksForEdition(links, ""), [plex(""), silo]);
  // A server without that edition still offers what it has.
  assert.deepEqual(playbackLinksForEdition(links, "imax"), links);
});
