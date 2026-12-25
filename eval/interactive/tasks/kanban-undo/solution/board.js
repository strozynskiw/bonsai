// The board's data. Knows nothing about the page.
export class Board {
  constructor(columns = ["Todo", "Doing", "Done"]) {
    this.columns = columns.map((name) => ({ name, cards: [] }));
    this.nextId = 1;
    this.past = [];
    this.future = [];
  }

  // Runs `change` and remembers the state before it if anything changed.
  record(change) {
    const before = JSON.stringify(this.columns);
    const result = change();
    if (JSON.stringify(this.columns) !== before) {
      this.past.push(before);
      if (this.past.length > 50) this.past.shift();
      this.future = [];
    }
    return result;
  }

  step(from, to) {
    if (!from.length) return false;
    to.push(JSON.stringify(this.columns));
    this.columns = JSON.parse(from.pop());
    return true;
  }

  undo() {
    return this.step(this.past, this.future);
  }

  redo() {
    return this.step(this.future, this.past);
  }

  column(name) {
    const column = this.columns.find((c) => c.name === name);
    if (!column) throw new Error(`No column "${name}"`);
    return column;
  }

  add(name, title) {
    const text = title.trim();
    if (!text) return null;
    const card = { id: this.nextId++, title: text };
    this.record(() => this.column(name).cards.push(card));
    return card.id;
  }

  find(id) {
    for (const column of this.columns) {
      const index = column.cards.findIndex((card) => card.id === id);
      if (index >= 0) return { column, index };
    }
    throw new Error(`No card ${id}`);
  }

  rename(id, title) {
    const { column, index } = this.find(id);
    this.record(() => {
      column.cards[index].title = title.trim() || column.cards[index].title;
    });
  }

  remove(id) {
    const { column, index } = this.find(id);
    this.record(() => column.cards.splice(index, 1));
  }

  move(id, name, index) {
    const from = this.find(id);
    const target = this.column(name);
    this.record(() => {
      const [card] = from.column.cards.splice(from.index, 1);
      const shift = from.column === target && from.index < index ? 1 : 0;
      target.cards.splice(index - shift, 0, card);
    });
  }
}
