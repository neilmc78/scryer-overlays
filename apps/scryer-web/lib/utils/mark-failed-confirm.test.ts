import assert from "node:assert/strict";
import test from "node:test";

import { markFailedCutsPrivateSeeding } from "./mark-failed-confirm.ts";

test("a private torrent still seeding toward its goal is at risk", () => {
  assert.equal(
    markFailedCutsPrivateSeeding({ isPrivate: true, seedingState: "SEEDING" }),
    true,
  );
  assert.equal(
    markFailedCutsPrivateSeeding({
      isPrivate: true,
      seedingState: "HELD_PRIVATE",
    }),
    true,
  );
});

test("a public, unknown or finished torrent is not", () => {
  for (const item of [
    { isPrivate: false, seedingState: "SEEDING" as const },
    { isPrivate: null, seedingState: "SEEDING" as const },
    { isPrivate: true, seedingState: "GOAL_MET" as const },
    { isPrivate: true, seedingState: "NONE" as const },
    { isPrivate: true, seedingState: null },
  ]) {
    assert.equal(
      markFailedCutsPrivateSeeding(item),
      false,
      JSON.stringify(item),
    );
  }
});
