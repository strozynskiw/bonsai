// Draw at pixel-art resolution with a fixed seed so resizing keeps the same scenery.
const scenes = document.querySelectorAll(".scene");
const resize = new ResizeObserver((entries) => {
  for (const entry of entries) paint(entry.target);
});
for (const scene of scenes) resize.observe(scene);
window.addEventListener("themechange", () => scenes.forEach(paint));

function paint(page) {
  const canvas = page.querySelector("canvas");
  const ctx = canvas.getContext("2d");
  const W = page.clientWidth,
    H = page.clientHeight,
    phone = W <= 610;
  const full = page.classList.contains("landscape"),
    night = page.classList.contains("night") || document.documentElement.dataset.theme === "dark";
  const unit = Math.min(5, Math.max(2, Math.round(W / 310))),
    w = (canvas.width = Math.ceil(W / unit)),
    h = (canvas.height = Math.round(H / unit));
  const base = h + 1;
  let seed = 217;
  function rand() {
    seed = (seed * 16807) % 2147483647;
    return seed / 2147483647;
  }
  function rect(x, y, a, b, c) {
    ctx.fillStyle = c;
    ctx.fillRect(Math.round(x), Math.round(y), Math.round(a), Math.round(b));
  }
  function dot(x, y, c) {
    rect(x, y, 1, 1, c);
  }
  function oval(x, y, rx, ry, c) {
    for (let d = -Math.floor(ry); d <= ry; d++) {
      const edge = Math.round(rx * Math.sqrt(Math.max(0, 1 - (d * d) / (ry * ry))));
      rect(x - edge, y + d, 2 * edge + 1, 1, c);
    }
  }
  const sky = night
    ? ["#3a6766", "#335c5a", "#28504f", "#1b4341", "#102e2d"]
    : ["#d2e0cd", "#b7cfbd", "#8fb7a5", "#598d79", "#285d4f"];
  const left = full ? (phone ? 0.53 : 0.765) : 0.85;
  const scale = full
    ? Math.min(w / (phone ? 173 : 308), (base - 10) / (phone ? 260 : 173), phone ? 2.06 / unit : 350 / unit)
    : 1;
  const peak = full
    ? phone
      ? Math.min(126 * scale, 235 / unit)
      : Math.min(155 * scale, base * 0.85)
    : Math.min(136 / unit, base * 0.4);
  const center = left * w;
  if (night)
    for (let i = 0; i < 94; i++) {
      const x = rand() * w,
        y = rand() * base;
      if ((full && x > w * 0.56 && y > base - peak * 1.1) || (!full && (x < w * 0.12 || x > w * 0.88)))
        dot(x, y, rand() > 0.88 ? "#ecd8a1" : "#658b80");
    }
  if (full) {
    const sx = center + 25 * scale,
      sy = base - peak * 0.83;
    oval(sx, sy, 19 * scale, 19 * scale, night ? "#f5e5ad" : "#ffcc81");
    for (let i = 0; i < 15; i++) {
      let x = center + (rand() - 0.5) * 155 * scale,
        y = base - peak * (0.48 + rand() * 0.45);
      rect(x, y, scale * (6 + rand() * 19), 1, night ? "#456b6b" : "#e7e6cc");
    }
  }
  function pine(x, y, size, c) {
    for (let r = 1; r < size; r++) {
      const d = Math.round((r + 1) * 0.23 * (1 + Math.sin(r * 1.8) * 0.25));
      rect(x - d, y - size + r, 2 * d + 1, 1, c);
    }
  }
  for (let layer = 0; layer < 4; layer++) {
    let noise = 0;
    for (let x = 0; x < w; x++) {
      noise = noise * 0.91 + rand() - 0.5;
      let u = x / w;
      let z =
        (Math.sin(u * 13 + 2 * layer) +
          Math.sin(u * 23 + layer * 0.4) * 0.43 +
          Math.cos(u * 43 + 1.6 * layer) * 0.24) *
        0.09;
      const amp = full && !phone ? 0.135 + Math.pow(u, 3) * 0.95 : full ? 0.78 : 0.95;
      const ht = peak * (0.82 - layer * 0.15 + z) * amp;
      const y = base - Math.max(2, Math.round(ht + noise));
      rect(x, y, 1, base - y, sky[layer]);
      if (layer >= 2 && rand() < 0.21)
        pine(x, y + 1, Math.max(3, Math.floor((0.04 + rand() * 0.12) * peak * amp)), sky[layer]);
    }
  }
  if (!full) return;
  const X = (x) => Math.round(center + x * scale),
    Y = (y) => Math.round(base + y * scale);
  const water = Y(-22);
  rect(0, water, w, base - water, night ? "#366365" : "#a8cdc0");
  for (let i = 0; i < 140; i++)
    rect(rand() * w, water + rand() * (base - water), 1 + rand() * 12, 1, sky[Math.floor(rand() * 3)]);
  const rock = night
    ? ["#132321", "#253934", "#465641", "#839454"]
    : ["#193c34", "#335c4c", "#617a51", "#98b764"];
  let n = 0;
  for (let x = X(-69); x < w; x++) {
    n = n * 0.8 + rand() - 0.5;
    const a = (x - center) / scale,
      y = Math.round(Y(-26) + Math.max(0, -a - 12) * 0.38 * scale + Math.sin(x * 0.15) * 1.3 + n);
    rect(x, y, 1, base - y, rock[0]);
    rect(x, y, 1, Math.max(2, rand() * 8), rock[1]);
    rect(x, y, 1, 3, rock[2]);
    if (rand() > 0.24) rect(x, y - 1, 1, 2, rock[3]);
    if (rand() > 0.89) rect(x, y - 3, 1, 3, rock[2]);
  }
  const bark = night
    ? ["#0c201e", "#382e29", "#754e36", "#bc8651"]
    : ["#253329", "#554331", "#8c6244", "#ce915e"];
  function limb(nodes) {
    for (let i = 1; i < nodes.length; i++) {
      const [a, b, r] = nodes[i - 1],
        [x, y, t] = nodes[i],
        m = Math.ceil(Math.hypot(x - a, y - b) * scale * 1.5);
      for (let j = 0; j <= m; j++) {
        const k = j / m,
          px = X(a + (x - a) * k),
          py = Y(b + (y - b) * k),
          s = Math.max(1, Math.round((r + (t - r) * k) * scale));
        oval(px, py, s, s, bark[0]);
        if (s > 1) oval(px - 1, py, s - 1, s - 1, bark[1]);
        if (s > 2) rect(px - s + 1, py - 1, Math.ceil(s * 0.48), 2, bark[2]);
        if (s > 3 && rand() > 0.5) dot(px - s + 1, py - 1, bark[3]);
      }
    }
  }
  limb([
    [-2, -28, 8],
    [6, -36, 7],
    [9, -44, 7],
    [7, -52, 6],
    [-4, -61, 5],
    [-10, -69, 5],
    [-8, -76, 4],
    [1, -82, 4],
    [6, -89, 3],
    [2, -101, 1],
  ]);
  limb([
    [-1, -31, 5],
    [-14, -28, 3],
    [-25, -26, 1],
  ]);
  limb([
    [3, -30, 6],
    [12, -28, 3],
    [19, -27, 1],
  ]);
  limb([
    [6, -49, 4],
    [20, -56, 3],
    [33, -55, 2],
    [46, -65, 1],
  ]);
  limb([
    [18, -56, 2],
    [24, -66, 2],
    [23, -74, 1],
  ]);
  limb([
    [-8, -68, 4],
    [-20, -66, 3],
    [-33, -60, 3],
    [-46, -61, 2],
    [-54, -68, 1],
  ]);
  limb([
    [-29, -62, 2],
    [-35, -73, 1],
    [-45, -76, 1],
  ]);
  limb([
    [-7, -77, 3],
    [-18, -83, 2],
    [-23, -95, 1],
  ]);
  limb([
    [1, -83, 3],
    [22, -83, 2],
    [33, -91, 1],
  ]);
  limb([
    [2, -43, 3],
    [-13, -46, 2],
    [-24, -53, 1],
  ]);
  const leaves = night
    ? ["#0b2923", "#134533", "#286646", "#4a8954", "#8ab461", "#c7d97b"]
    : ["#143f30", "#1f5a3f", "#33764b", "#56944a", "#8cb74f", "#c4d875"];
  function crown(x, y, r) {
    let pts = [];
    for (let j = 0; j < 20; j++) {
      const dx = (rand() - 0.5) * 1.75,
        dy = rand() * 0.36 - 0.32 * (1 - dx * dx);
      pts.push([x + r * dx, y + r * dy, r * (0.18 + rand() * 0.28)]);
    }
    for (let layer = 0; layer < 4; layer++) {
      for (const [a, b, c] of pts) {
        const rx = Math.max(1, c * scale * (1 - 0.12 * layer)),
          ry = Math.max(1, rx * 0.57);
        const px = X(a - layer * 0.6),
          py = Y(b + 2 - layer * 1.9);
        oval(px, py, rx, ry, leaves[layer]);
        for (let i = 0; i < rx; i++) {
          const dx = rand() * 2 - 1;
          rect(
            px + dx * rx,
            py - Math.sqrt(1 - dx * dx) * ry - rand() * 2,
            1 + rand() * 2,
            1 + rand() * 2,
            leaves[layer + (rand() > 0.7 ? 1 : 0)],
          );
        }
      }
    }
    for (let j = 0; j < r * 1.6; j++) {
      const f = rand() * 1.7 - 0.85;
      const px = X(x + r * f),
        py = Y(y - r * (1 - f * f) * 0.35 - 3 - rand() * 4);
      rect(px, py, 1 + rand() * 2, 1, leaves[rand() > 0.83 ? 5 : 4]);
    }
  }
  [
    [-49, -67, 17],
    [-31, -76, 17],
    [42, -65, 16],
    [22, -73, 12],
    [-26, -90, 17],
    [29, -91, 16],
    [3, -103, 22],
    [-24, -53, 13],
  ].forEach((args) => crown(...args));
}
