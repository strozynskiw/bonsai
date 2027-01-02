// Draw at pixel-art resolution with a fixed seed so resizing keeps the same scenery.
const scenes = document.querySelectorAll(".scene");
const resize = new ResizeObserver((entries) => {
  for (const entry of entries) paint(entry.target);
});
for (const scene of scenes) resize.observe(scene);
const landmarks = document.querySelectorAll("canvas[data-landmark]");
landmarks.forEach(paintLandmark);
window.addEventListener("themechange", () => {
  scenes.forEach(paint);
  landmarks.forEach(paintLandmark);
});

function pixelBrush(canvas, seed) {
  const ctx = canvas.getContext("2d");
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
  function fir(x, y, r, c) {
    for (let j = 0; j < r; j++) {
      const v = Math.floor(j * (0.19 + 0.075 * Math.sin(j * 2.7)));
      rect(x - v, y - r + j, v * 2 + 1, 1, c);
    }
    rect(x, y - 1, 1, 3, c);
  }
  return { rand, rect, dot, oval, fir };
}

function paint(page) {
  const canvas = page.querySelector("canvas");
  const W = page.clientWidth,
    H = page.clientHeight,
    phone = W <= 610;
  const full = page.classList.contains("landscape"),
    night = page.classList.contains("night") || document.documentElement.dataset.theme === "dark";
  const unit = Math.min(5, Math.max(2, Math.round(W / 310))),
    w = (canvas.width = Math.ceil(W / unit)),
    h = (canvas.height = Math.round(H / unit));
  const base = h + 1;
  if (page.dataset.lake) {
    paintLake(canvas, page.dataset.lake, unit);
    return;
  }
  const { rand, rect, dot, oval } = pixelBrush(canvas, 217);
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

// The feature demos share a lakeshore, with a different skyline and moon for each page.
function paintLake(canvas, feature, unit) {
  const palettes = {
    "project-memory": ["#456869", "#335c5a", "#28504f", "#1b4341", "#102e2d", "#081f21"],
    "desktop-web": ["#4c6875", "#375a6c", "#284c5e", "#1d414d", "#112f38", "#0a2229"],
    "custom-skills": ["#726873", "#5e5e66", "#3b5055", "#294545", "#153333", "#0a2327"],
    "scripts-ci": ["#496769", "#396161", "#285459", "#1a444c", "#12343a", "#092329"],
  };
  const colors = palettes[feature];
  const index = Object.keys(palettes).indexOf(feature);
  const { width: w, height: h } = canvas;
  const { rand, rect, dot, oval, fir } = pixelBrush(canvas, 807 + index * 214);
  const peak = Math.round(Math.min(158, canvas.clientWidth * 0.24 + 24) / unit);
  const lake = h - Math.round(peak * 0.18);
  const crescent = feature === "desktop-web" || feature === "scripts-ci";
  const moonX = Math.round(w * (crescent ? 0.103 : 0.897));
  const moonY = h - Math.round(peak * 0.94);
  const size = Math.round(Math.min(w * 0.036, peak * 0.16));
  for (let n = 0; n < 150; n++) {
    const x = rand() * w,
      y = rand() * h * 0.89;
    if (x < w * 0.12 || x > w * 0.88) dot(x, y, rand() > 0.84 ? "#fde3a7" : "#6c9395");
  }
  oval(moonX, moonY, size, size, "#ffdf9a");
  if (crescent) {
    const sky = getComputedStyle(canvas.parentElement).backgroundColor;
    oval(moonX + Math.ceil(size * 0.46), moonY - Math.ceil(size * 0.25), size - 1, size - 1, sky);
  }
  for (let n = 0; n < 12; n++) {
    rect(
      moonX + rand() * size * 5 - size * 3,
      moonY + rand() * size * 2,
      size * rand() * 2 + 3,
      1,
      n % 4 ? "#709092" : "#fed69b",
    );
  }
  for (let j = 0; j < 5; j++) {
    let noise = 0;
    for (let x = 0; x < w; x++) {
      noise = noise * 0.89 + rand() - 0.5;
      const u = x / w,
        t = u * 14 + j * 1.6 + index * 0.6;
      const ridge = 0.66 - j * 0.114 + Math.sin(t) * 0.083 + Math.cos(t * 2.15) * 0.042;
      const y = lake - Math.round(peak * ridge * (0.6 + Math.abs(u - 0.5) * 0.8) + noise);
      rect(x, y, 1, h - y, colors[j]);
      if (j > 1 && rand() < 0.23) fir(x, y + 1, Math.floor(peak * (0.03 + 0.13 * rand())), colors[j]);
    }
  }
  rect(0, lake, w, h - lake, colors[2]);
  for (let n = 0; n < 112; n++) {
    const x = rand() * w;
    rect(
      x,
      lake + rand() * (h - lake),
      1 + rand() * 9,
      1,
      Math.abs(moonX - x) < 8 ? "#efcb8d" : colors[1 + Math.floor(rand() * 4)],
    );
  }
  const ink = colors[5];
  for (let x = 0; x < w; x++) {
    const edge = Math.abs(x / w - 0.5);
    if (edge < 0.23) continue;
    const y = h - (edge - 0.23) * peak * 0.91 + Math.sin(x * 0.2) * 1.6;
    rect(x, y, 1, h - y, ink);
    if (edge > 0.33 && rand() < 0.2) fir(x, y, Math.round(peak * (edge - 0.29) * (1 + rand() * 2.2)), ink);
  }
  const cx = Math.round(w * (crescent ? 0.83 : 0.17)),
    cy = lake - 3;
  rect(cx - 8, cy + 3, 16, 2, ink);
  rect(cx - 6, cy - 3, 12, 7, ink);
  for (let j = 0; j < 5; j++) rect(cx - 3 - j, cy - 8 + j, 7 + 2 * j, 1, ink);
  rect(cx - 8, cy - 4, 17, 1, ink);
  for (const k of [-4, 0, 3]) rect(cx + k, cy - 2, 2, 3, "#ffcd77");
  if (!crescent) {
    rect(cx - 4, cy - 10, 9, 3, ink);
    for (let j = 0; j < 5; j++) rect(cx - 1 - j, cy - 15 + j, 3 + 2 * j, 1, ink);
    rect(cx, cy - 18, 1, 5, ink);
    rect(cx, cy - 10, 1, 2, "#fbd296");
  }
}

// The three directory illustrations use the same fixed pixel grid at every viewport size.
function paintLandmark(canvas) {
  const landmark = canvas.dataset.landmark;
  const k = ["lantern", "bridge", "gate"].indexOf(landmark);
  const { width: w, height: h } = canvas;
  const { rand, rect, oval, fir } = pixelBrush(canvas, 327 + k * 427);
  const dark = document.documentElement.dataset.theme === "dark";
  const daylight = [
    ["#ffedbf", "#ffba62", "#eeb783", "#cb8b61", "#976646", "#425849", "#193f37", "#ffdb76", "#f9964c"],
    ["#dfecd6", "#fff7c0", "#accbb7", "#75a993", "#538a75", "#326251", "#163e36", "#c1d873", "#81b56d"],
    ["#b6d6d4", "#fff0ba", "#8ababb", "#619499", "#436e7b", "#305465", "#173b41", "#b9d578", "#81b578"],
  ];
  const evenings = [
    ["#684853", "#ffd696", "#96595b", "#804751", "#683d47", "#352f37", "#1f292d", "#f0b666", "#cc7454"],
    ["#2f5754", "#eaf6bb", "#3e7069", "#315f5b", "#24504c", "#173f3e", "#102d2b", "#b1d577", "#66945d"],
    ["#283f54", "#fff0ba", "#385a6c", "#325368", "#274457", "#193344", "#102931", "#a4c46c", "#6b975f"],
  ];
  const [sky, sun, far, mid, near, pine, ink, hi, grass] = (dark ? evenings : daylight)[k];
  rect(0, 0, w, h, sky);
  if (dark) {
    for (let i = 0; i < w / 7; i++) rect(rand() * w, rand() * h * 0.58, 1, 1, rand() < 0.25 ? sun : far);
  } else {
    for (let i = 0; i < 9; i++) rect(rand() * w, rand() * h * 0.38, rand() * 15 + 4, 1, sun);
  }
  const radius = landmark === "lantern" ? 8 : 6;
  oval([103, 40, 107][k], 12, radius, radius, sun);
  if (landmark === "gate") oval(105, 10, 5, 5, sky);
  [far, mid, near, pine].forEach((c, j) => {
    let a = 0;
    for (let x = 0; x < w; x++) {
      a = 0.85 * a + rand() - 0.5;
      const f = 1.6 * j + k * 2 + x * 0.057;
      const y = h * (0.41 + j * 0.14) + Math.sin(f) * 5 + Math.cos(1.63 * f) * 3 + a;
      rect(x, y, 1, h, c);
      if (j >= 2 && rand() < 0.22) fir(x, y + 1, 2 + Math.floor(rand() * 7), c);
    }
  });
  rect(0, 34, w, 14, mid);
  for (let i = 0; i < 68; i++)
    rect(rand() * w, 34 + rand() * 12, rand() * 9 + 1, 1, rand() < 0.6 ? far : near);
  for (let x = 0; x < w; x++) {
    const y = 34 + Math.sin(x * 0.125) * 1.5 + Math.max(0, 35 - Math.abs(x - 69)) * 0.39;
    rect(x, y, 1, h, ink);
    rect(x, y - 1, 1, 2, grass);
    if (rand() < 0.4) rect(x, y - 2, 1, 2, hi);
  }
  for (const x of [3, 11, 18, 28, 119, 128, 135, 143])
    fir(x, 35, Math.round(9 + Math.abs(x - 72) * rand() * 0.28), ink);
  if (landmark === "lantern") {
    const x = 45;
    rect(x - 3, 26, 6, 12, ink);
    rect(x - 5, 33, 10, 4, ink);
    rect(x - 7, 37, 14, 2, ink);
    rect(x - 6, 19, 12, 9, ink);
    rect(x - 4, 20, 8, 6, sun);
    rect(x, 19, 1, 8, ink);
    for (let i = 0; i < 6; i++) rect(x - 4 - i, 13 + i, 8 + i * 2, 1, ink);
    rect(x - 11, 18, 22, 2, ink);
    rect(x - 2, 10, 4, 4, ink);
    rect(x - 1, 8, 2, 2, ink);
    rect(x - 8, 16, 6, 1, hi);
    for (let i = 0; i < 17; i++) rect(41 + rand() * 9, 39 + rand() * 7, 2, 1, sun);
  } else if (landmark === "bridge") {
    for (let i = -38; i <= 38; i++) {
      const x = 72 + i,
        y = 28 + Math.round(i * i * 0.006);
      rect(x, y, 1, 4, ink);
      rect(x, y - 1, 1, 1, hi);
      rect(x, y - 7, 1, 2, ink);
      if (i % 9 === 0) rect(x - 1, y - 9, 2, 9, ink);
    }
    rect(49, 33, 4, 10, ink);
    rect(93, 33, 4, 10, ink);
  } else {
    const gold = dark ? "#de8860" : "#b9583e";
    rect(44, 13, 4, 26, ink);
    rect(68, 13, 4, 26, ink);
    rect(44, 13, 2, 20, gold);
    rect(68, 13, 2, 20, gold);
    rect(39, 18, 38, 3, ink);
    rect(38, 18, 38, 2, gold);
    rect(55, 12, 5, 7, ink);
    rect(37, 11, 42, 3, gold);
    rect(34, 9, 48, 3, ink);
    rect(33, 8, 6, 2, ink);
    rect(77, 8, 6, 2, ink);
    rect(42, 34, 8, 7, ink);
    rect(66, 34, 8, 7, ink);
  }
}
