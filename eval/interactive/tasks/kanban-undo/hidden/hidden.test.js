import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import { Board } from "./board.js";

const titles = (board, name = "Todo") => board.column(name).cards.map((c) => c.title).join("");
const abcd = () => {
  const board = new Board();
  const ids = [..."abcd"].map((t) => board.add("Todo", t));
  return { board, ids };
};

test("undo and redo every kind of change", () => {
  const { board, ids } = abcd();
  board.move(ids[0], "Done", 0);
  board.rename(ids[1], "B");
  board.remove(ids[2]);
  assert.equal(titles(board), "Bd");
  assert.equal(board.undo(), true);
  assert.equal(titles(board), "Bcd");
  assert.equal(board.undo(), true);
  assert.equal(titles(board), "bcd");
  assert.equal(board.undo(), true);
  assert.equal(titles(board), "abcd");
  assert.equal(titles(board, "Done"), "");
  for (let i = 0; i < 3; i++) assert.equal(board.redo(), true);
  assert.equal(board.redo(), false);
  assert.equal(titles(board), "Bd");
  assert.equal(titles(board, "Done"), "a");
});

test("a new change forgets what could be redone", () => {
  const { board } = abcd();
  board.undo();
  board.add("Todo", "x");
  assert.equal(board.redo(), false);
  assert.equal(titles(board), "abcx");
});

test("ids stay unique after undo", () => {
  const { board } = abcd();
  board.undo();
  board.add("Todo", "x");
  const ids = board.column("Todo").cards.map((c) => c.id);
  assert.equal(new Set(ids).size, ids.length);
});

test("at most fifty steps", () => {
  const board = new Board();
  for (let i = 0; i < 60; i++) board.add("Todo", "x");
  let steps = 0;
  while (board.undo()) steps++;
  assert.equal(steps, 50);
  assert.equal(board.column("Todo").cards.length, 10);
});

test("changes that change nothing are no step", () => {
  const { board, ids } = abcd();
  board.add("Todo", "  ");
  board.rename(ids[0], "a");
  assert.throws(() => board.move(999, "Todo", 0));
  assert.throws(() => board.move(ids[0], "Nowhere", 0));
  assert.equal(titles(board), "abcd", "a failed move must not lose the card");
  board.undo();
  assert.equal(titles(board), "abc");
});

test("a card lands before the card it was dropped on", () => {
  let { board, ids } = abcd();
  board.move(ids[0], "Todo", 2);
  assert.equal(titles(board), "bacd");
  ({ board, ids } = abcd());
  board.move(ids[3], "Todo", 1);
  assert.equal(titles(board), "adbc");
  ({ board, ids } = abcd());
  board.move(ids[0], "Todo", 4);
  assert.equal(titles(board), "bcda");
});

test("the page has both buttons, the keys and a dark look", () => {
  const app = fs.readFileSync("app.js", "utf8"), html = fs.readFileSync("index.html", "utf8");
  assert.match(app + html, /undo/i);
  assert.match(app + html, /redo/i);
  assert.match(app, /metaKey/);
  assert.match(app, /disabled/);
  assert.match(fs.readFileSync("style.css", "utf8"), /prefers-color-scheme|light-dark\(/);
});
