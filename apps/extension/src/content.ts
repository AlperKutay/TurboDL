import type { ExtensionMessage, MessageReply } from "./messages";

const MIN_WIDTH = 200;
const MIN_HEIGHT = 120;
const LABEL = "⬇ TurboDL";
let bar: HTMLDivElement | null = null;
let button: HTMLButtonElement | null = null;
let current: HTMLVideoElement | null = null;
let hideTimer = 0;
let lastCheck = 0;
// The page address the user closed the button on; it stays hidden until the address changes.
let dismissedUrl: string | null = null;

const STYLE = `
  .bar {
    position: fixed; display: none; align-items: stretch; border-radius: 8px; overflow: hidden;
    box-shadow: 0 2px 10px rgba(0, 0, 0, 0.35); opacity: 0.95;
    background: linear-gradient(135deg, #3b6cf6, #7c3aed);
  }
  .bar:hover { opacity: 1; }
  button {
    border: 0; margin: 0; background: transparent; color: #fff; cursor: pointer;
    font: 600 13px/1.2 system-ui, -apple-system, "Segoe UI", sans-serif; white-space: nowrap;
  }
  button:hover { background: rgba(255, 255, 255, 0.14); }
  .send { padding: 7px 10px 7px 12px; }
  .close {
    padding: 0 9px; font-size: 15px; line-height: 1;
    border-left: 1px solid rgba(255, 255, 255, 0.3);
  }
`;

function ensureBar(): { bar: HTMLDivElement; button: HTMLButtonElement } {
  if (bar && button) return { bar, button };
  const host = document.createElement("div");
  host.style.cssText = "all: initial; position: fixed; top: 0; left: 0; width: 0; height: 0; z-index: 2147483647;";
  const root = host.attachShadow({ mode: "open" });
  const style = document.createElement("style");
  style.textContent = STYLE;
  const wrap = document.createElement("div");
  wrap.className = "bar";
  const sendButton = document.createElement("button");
  sendButton.type = "button";
  sendButton.className = "send";
  sendButton.textContent = LABEL;
  const close = document.createElement("button");
  close.type = "button";
  close.className = "close";
  close.textContent = "×";
  close.title = "Hide on this page";
  close.setAttribute("aria-label", "Hide TurboDL button");
  wrap.append(sendButton, close);
  root.append(style, wrap);
  sendButton.addEventListener("click", (e) => {
    e.preventDefault();
    e.stopPropagation();
    void send();
  });
  close.addEventListener("click", (e) => {
    e.preventDefault();
    e.stopPropagation();
    dismissedUrl = location.href;
    window.clearTimeout(hideTimer);
    wrap.style.display = "none";
  });
  wrap.addEventListener("mouseenter", () => window.clearTimeout(hideTimer));
  wrap.addEventListener("mouseleave", scheduleHide);
  (document.body ?? document.documentElement).appendChild(host);
  bar = wrap;
  button = sendButton;
  return { bar, button };
}

function videoAt(x: number, y: number): HTMLVideoElement | null {
  const videos = document.getElementsByTagName("video");
  for (let i = 0; i < videos.length; i++) {
    const r = videos[i].getBoundingClientRect();
    if (r.width < MIN_WIDTH || r.height < MIN_HEIGHT) continue;
    if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) return videos[i];
  }
  return null;
}

function place(video: HTMLVideoElement): void {
  const { bar: b } = ensureBar();
  b.style.display = "flex";
  const r = video.getBoundingClientRect();
  b.style.top = `${Math.max(4, r.top + 10)}px`;
  b.style.left = `${Math.max(4, r.right - b.offsetWidth - 10)}px`;
  current = video;
}

function scheduleHide(): void {
  window.clearTimeout(hideTimer);
  hideTimer = window.setTimeout(() => {
    if (bar) bar.style.display = "none";
  }, 2500);
}

async function send(): Promise<void> {
  const { button: b } = ensureBar();
  b.textContent = "Sending…";
  const src = current?.currentSrc || current?.src || undefined;
  const msg: ExtensionMessage = { type: "media-request", pageUrl: location.href, title: document.title, srcUrl: src };
  try {
    const reply = (await chrome.runtime.sendMessage(msg)) as MessageReply | undefined;
    b.textContent = reply?.ok ? "✓ Sent" : "TurboDL is not running";
  } catch {
    b.textContent = "Reload the page";
  }
  window.setTimeout(() => {
    b.textContent = LABEL;
  }, 2500);
}

document.addEventListener(
  "mousemove",
  (e) => {
    const now = performance.now();
    if (now - lastCheck < 80) return;
    lastCheck = now;
    if (dismissedUrl === location.href) return;
    const video = videoAt(e.clientX, e.clientY);
    if (video) {
      place(video);
      scheduleHide();
    }
  },
  { passive: true, capture: true },
);
