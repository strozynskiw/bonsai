const root = document.documentElement;
const themeButton = document.querySelector(".appearance");
const systemTheme = matchMedia("(prefers-color-scheme: dark)");
let preference;
try {
  preference = localStorage.getItem("bonsai-theme");
} catch {
  // A blocked storage API shouldn't disable the appearance toggle.
}

function applyTheme() {
  const scheme = preference || (systemTheme.matches ? "dark" : "light");
  root.dataset.theme = scheme;
  const dark = scheme === "dark";
  themeButton.setAttribute("aria-label", dark ? "Use light theme" : "Use dark theme");
  themeButton.firstElementChild.style.display = dark ? "none" : "";
  themeButton.lastElementChild.style.display = dark ? "" : "none";
  window.dispatchEvent(new Event("themechange"));
}
themeButton.addEventListener("click", () => {
  preference = root.dataset.theme === "dark" ? "light" : "dark";
  applyTheme();
  try {
    localStorage.setItem("bonsai-theme", preference);
  } catch {
    /* Session only. */
  }
});
systemTheme.addEventListener("change", applyTheme);
applyTheme();
themeButton.hidden = false;

const menu = document.querySelector(".menu");
const panel = menu.querySelector("nav");
const compactMenu = matchMedia("(max-width: 610px)");
const groups = Array.from(panel.querySelectorAll("section"));
let expanded = panel.querySelector("[aria-current]")?.closest("section") || groups[0];

// Keep the panel directly after its trigger in the tab order and make room above the hero.
new ResizeObserver(() => {
  menu.parentElement.style.setProperty("--menu-height", panel.offsetHeight + "px");
}).observe(panel);

function showGroups() {
  for (const group of groups) {
    const links = group.querySelector("div");
    links.hidden = compactMenu.matches && group !== expanded;
    group.querySelector("button")?.setAttribute("aria-expanded", String(!links.hidden));
  }
}

function fitMenu() {
  for (const group of groups) {
    const heading = group.querySelector("h2");
    const label = heading.textContent;
    if (compactMenu.matches) {
      const button = document.createElement("button");
      button.textContent = label;
      button.setAttribute("aria-controls", group.querySelector("div").id);
      button.addEventListener("click", () => {
        expanded = expanded === group ? null : group;
        showGroups();
      });
      heading.replaceChildren(button);
    } else {
      heading.textContent = label;
    }
  }
  showGroups();
}
compactMenu.addEventListener("change", fitMenu);
fitMenu();

// Existing bookmarks pointed to the old feature strip.
function openFeatures() {
  if (location.hash === "#features") {
    menu.open = true;
    menu.querySelector("summary").focus({ preventScroll: true });
    menu.parentElement.scrollIntoView();
  }
}
window.addEventListener("hashchange", openFeatures);
openFeatures();

document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && menu.open) {
    menu.open = false;
    menu.querySelector("summary").focus();
  }
});
for (const name of ["click", "focusin"]) {
  document.addEventListener(name, (event) => {
    // Let pointer clicks finish before moving the content under the pointer.
    if (name === "focusin" && !event.target.matches(":focus-visible")) return;
    if (!menu.contains(event.target) || (name === "click" && event.target.closest("a"))) menu.open = false;
  });
}

// Each choice may control several parts of an example, including its guide link.
for (const group of document.querySelectorAll("[data-switch]")) {
  const choices = group.querySelectorAll("[data-choice]");
  const panels = group.querySelectorAll("[data-panel]");
  function select(choice) {
    for (const button of choices) button.setAttribute("aria-pressed", button === choice);
    for (const panel of panels) panel.hidden = panel.dataset.panel !== choice.dataset.choice;
  }
  for (const button of choices) {
    button.addEventListener("click", () => select(button));
    if (button.getAttribute("aria-pressed") === "true") select(button);
  }
}

// Simulated approval in the Desktop & web example.
const workspace = document.querySelector(".workspace");
if (workspace) {
  const reset = workspace.querySelector('[data-answer="pending"]');
  for (const button of workspace.querySelectorAll("[data-answer]")) {
    button.addEventListener("click", () => {
      for (const panel of workspace.querySelectorAll("[data-approval]")) {
        panel.hidden = panel.dataset.approval !== button.dataset.answer;
      }
      reset.hidden = button === reset;
      const next = reset.hidden ? workspace.querySelector('[data-answer="allowed"]') : reset;
      next.focus({ preventScroll: true });
    });
  }
}

const models = document.querySelector(".handoff");
if (models) {
  const [plan, code] = models.querySelectorAll("select");
  function describeHandoff() {
    models.querySelector(".handoff-note b").textContent =
      plan.value === code.value
        ? plan.value + " plans and edits"
        : plan.value + " plans, " + code.value + " edits";
  }
  models.addEventListener("change", describeHandoff);
  describeHandoff();
}

const install = document.getElementById("install");
if (install) {
  const links = install.querySelectorAll(".choices a");
  function updateDestination() {
    const target = document.getElementById(location.hash.slice(1));
    const details = target?.closest("details");
    if (details) details.open = true;
    const edition = location.hash === "#desktop" ? "#desktop" : "#cli";
    for (const link of links) {
      const current = link.hash === edition;
      document.querySelector(link.hash).hidden = !current;
      if (current) link.setAttribute("aria-current", "location");
      else link.removeAttribute("aria-current");
    }
    // A fragment can point into an initially hidden panel.
    if (location.hash === edition || target === install) install.scrollIntoView();
    if (details) target.scrollIntoView();
  }
  window.addEventListener("hashchange", updateDestination);
  updateDestination();

  for (const button of install.querySelectorAll("[data-copy]")) {
    const label = button.getAttribute("aria-label");
    let timer;
    button.addEventListener("click", async () => {
      try {
        // Release discovery may have updated the Cargo command since page load.
        await navigator.clipboard.writeText(button.dataset.copy);
        button.textContent = "Copied";
        button.setAttribute("aria-label", "Command copied");
      } catch {
        const range = document.createRange();
        range.selectNodeContents(button.parentNode.querySelector("code"));
        const selection = window.getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        button.textContent = "Selected";
        button.setAttribute("aria-label", "Command selected. Copy it manually.");
      }
      clearTimeout(timer);
      timer = setTimeout(() => {
        button.textContent = "Copy";
        button.setAttribute("aria-label", label);
      }, 2200);
    });
  }
}
root.classList.add("js");

const work = document.querySelector(".repo");
if (work) {
  const lanes = Array.from(work.querySelectorAll(".paths button")),
    decision = work.querySelector(".decision");
  let selected = 0,
    result = "pending",
    patch = false;
  function renderRepo() {
    lanes.forEach((lane, i) => lane.setAttribute("aria-pressed", String(selected === i)));
    lanes[0].querySelector("span").textContent = {
      pending: "Needs you",
      allow: "Tests passed",
      patch: "Tests passed",
      deny: "Not verified",
    }[result];
    const button = (id, label, style = "cta") =>
      '<button class="' + style + '" data-demo="' + id + '">' + label + "</button>";
    const outputs = {
      pending: [
        "Run the export tests?",
        "npm test -- export",
        "Simulated request. No command will run.",
        button("allow", "Allow once") + button("deny", "Decline", "cta alt"),
      ],
      allow: [
        "12 tests passed",
        "✓ Empty CSV keeps its header",
        "The patch is ready for your review.",
        button("review", "See patch", "cta alt") + button("reset", "Reset", "reset"),
      ],
      deny: [
        "Command declined",
        "npm test -- export",
        "The change remains unverified. The other agents can continue.",
        button("reset", "Try again", "cta alt"),
      ],
      patch: [
        "src/export.ts",
        "+ if (!rows.length) return header;",
        "12 tests passed. No changes committed.",
        button("reset", "Reset example", "cta alt"),
      ],
      docs: [
        "Review the guide",
        "docs/export.md",
        "One file changed in the docs worktree.",
        button("docs", "View diff"),
      ],
      diff: [
        "docs/export.md",
        "+ Empty exports keep the header.",
        "Only the guide changed in this worktree.",
        button("docs", "Back to summary", "cta alt"),
      ],
      cli: [
        "Improving CLI help",
        "src/cli/help.ts",
        "Adding a CSV export example to the help text. The other worktrees are unchanged.",
        button("first", "Check export task", "cta alt"),
      ],
    };
    const [title, cmd, note, actions] =
      outputs[selected === 0 ? result : selected === 1 ? (patch ? "diff" : "docs") : "cli"];
    decision.innerHTML =
      "<h3>" +
      title +
      "</h3><code>" +
      cmd +
      "</code><p>" +
      note +
      '</p><div class="more">' +
      actions +
      "</div>";
  }

  lanes.forEach(
    (b, i) =>
      (b.onclick = () => {
        selected = i;
        renderRepo();
      }),
  );
  decision.onclick = (e) => {
    const action = e.target.dataset.demo;
    if (!action) return;
    if (action === "first") selected = 0;
    else if (action === "docs") patch = !patch;
    else result = action === "reset" ? "pending" : action === "review" ? "patch" : action;
    renderRepo();
    decision.querySelector("button").focus({ preventScroll: true });
  };
  renderRepo();
}
