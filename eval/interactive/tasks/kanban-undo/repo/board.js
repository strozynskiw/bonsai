// The board's data. Knows nothing about the page.
export class Board {
  constructor(columns = ["Todo", "Doing", "Done"]) {
    this.columns = columns.map((name) => ({ name, cards: [] }));
    this.nextId = 1;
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
    this.column(name).cards.push(card);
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
    column.cards[index].title = title.trim() || column.cards[index].title;
  }

  remove(id) {
    const { column, index } = this.find(id);
    column.cards.splice(index, 1);
  }

  move(id, name, index) {
    const from = this.find(id);
    const target = this.column(name);
    const [card] = from.column.cards.splice(from.index, 1);
    target.cards.splice(index, 0, card);
  }
}
