import test from "node:test";
import assert from "node:assert/strict";
import { Board } from "./board.js";

test("cards move between columns", () => {
  const board = new Board();
  const id = board.add("Todo", " one ");
  board.move(id, "Done", 0);
  assert.equal(board.column("Todo").cards.length, 0);
  assert.equal(board.column("Done").cards[0].title, "one");
});
