import { Board } from "./board.js";

const board = new Board();
const root = document.getElementById("board");
board.add("Todo", "Write the report");
board.add("Todo", "Call the supplier");
board.add("Todo", "Book the van");

const [undo, redo] = ["Undo", "Redo"].map((name) => {
  const button = document.createElement("button");
  button.textContent = name;
  document.querySelector("header").append(button);
  return button;
});
undo.onclick = () => board.undo() && render();
redo.onclick = () => board.redo() && render();
document.addEventListener("keydown", (event) => {
  if (!(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== "z") return;
  event.preventDefault();
  if (event.shiftKey ? board.redo() : board.undo()) render();
});

function render() {
  undo.disabled = !board.past.length;
  redo.disabled = !board.future.length;
  root.replaceChildren(
    ...board.columns.map((column) => {
      const section = document.createElement("section");
      section.className = "column";
      const title = document.createElement("h2");
      title.textContent = column.name;
      section.append(title);
      column.cards.forEach((card, index) => {
        const item = document.createElement("div");
        item.className = "card";
        item.draggable = true;
        item.textContent = card.title;
        item.ondragstart = (event) => event.dataTransfer.setData("text/plain", card.id);
        item.ondragover = (event) => event.preventDefault();
        item.ondrop = (event) => {
          event.preventDefault();
          event.stopPropagation();
          board.move(Number(event.dataTransfer.getData("text/plain")), column.name, index);
          render();
        };
        item.ondblclick = () => {
          const text = prompt("Title", card.title);
          if (text !== null) board.rename(card.id, text);
          render();
        };
        section.append(item);
      });
      section.ondragover = (event) => event.preventDefault();
      section.ondrop = (event) => {
        board.move(Number(event.dataTransfer.getData("text/plain")), column.name, column.cards.length);
        render();
      };
      const add = document.createElement("button");
      add.textContent = "Add card";
      add.onclick = () => {
        const text = prompt("Title");
        if (text) board.add(column.name, text);
        render();
      };
      section.append(add);
      return section;
    }),
  );
}

render();
