const scene = document.querySelector(".scene");
const lens = scene.querySelector(".lens");
const [minus, plus] = scene.querySelectorAll("button");
const level = scene.querySelector("output");
let x = 1246 / 1600;
let y = 586 / 820;
let zoom = 2;
let drag;

function moveTo(cx, cy) {
  const rect = scene.getBoundingClientRect();
  const radius = lens.offsetWidth / 2;
  // 只在插图的可见区域移动，给标题和下载链接留出空间。
  const stacked = getComputedStyle(scene.parentElement).position === "relative";
  const width = scene.parentElement.clientWidth;
  const minX = (stacked ? 4 : width * 0.47) - rect.left + radius;
  const minY = stacked ? radius + rect.height * 0.15 : radius + document.querySelector("header").offsetHeight;
  const px = Math.max(minX, Math.min(cx, width - rect.left - radius - 6));
  const py = Math.max(minY, Math.min(cy, rect.height - radius - 18));
  x = px / rect.width;
  y = py / rect.height;
  lens.style.left = px + "px";
  lens.style.top = py + "px";
  lens.style.backgroundSize = `${rect.width * zoom}px ${rect.height * zoom}px`;
  lens.style.backgroundPosition = `${radius - px * zoom}px ${radius - py * zoom}px`;
}

function refresh() {
  const rect = scene.getBoundingClientRect();
  moveTo(x * rect.width, y * rect.height);
  level.value = zoom + "×";
  minus.disabled = zoom === 1;
  plus.disabled = zoom === 4;
}

lens.addEventListener("pointerdown", event => {
  if (!event.isPrimary || event.button !== 0) return;
  lens.setPointerCapture(event.pointerId);
  drag = { dx: event.clientX - lens.offsetLeft, dy: event.clientY - lens.offsetTop };
});
lens.addEventListener("pointermove", event => {
  if (drag && lens.hasPointerCapture(event.pointerId)) {
    moveTo(event.clientX - drag.dx, event.clientY - drag.dy);
  }
});
lens.addEventListener("lostpointercapture", () => { drag = undefined; });
lens.addEventListener("keydown", event => {
  const delta = { ArrowUp: [0, -1], ArrowDown: [0, 1], ArrowLeft: [-1, 0], ArrowRight: [1, 0] }[event.key];
  if (!delta) return;
  event.preventDefault();
  moveTo(lens.offsetLeft + delta[0] * 16, lens.offsetTop + delta[1] * 16);
});
minus.addEventListener("click", () => { zoom--; refresh(); });
plus.addEventListener("click", () => { zoom++; refresh(); });
scene.querySelector(".demo").hidden = false;
refresh();
const observer = new ResizeObserver(refresh);
observer.observe(scene);
observer.observe(scene.parentElement);
