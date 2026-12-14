// 小组件 of 网页读屏: the client's overlay card in an always-on-top Picture-in-Picture window
// (Chrome / Edge), or a small popup elsewhere. It is rendered through a portal from the page,
// so it lives exactly as long as the page's recording and shares its state.
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { OVERLAY_TITLE, OverlayCard, Switches } from "../../desktop/overlay-card";
import type { GrindSettings, Live } from "../../desktop/grind";
import { setTextLanguage, type Lang } from "../../desktop/i18n";
import { usePreferences } from "../providers";
type PipApi = { requestWindow(options: { width: number; height: number }): Promise<Window> };
const pipApi = () => (window as unknown as { documentPictureInPicture?: PipApi }).documentPictureInPicture;

const ROOT = "grind-widget";

/** Opens the widget window and gives it the page's styles; null when the browser refused. */
const widths: Record<string, number> = { slim: 296, compact: 730, standard: 330, detailed: 360, rail: 140, big: 290 };
const widthOf = (settings: GrindSettings) => (widths[settings.overlay.layout] ?? 330)
  + (settings.overlay.layout === "compact" && settings.overlay.fields.includes("dps") ? 110 : 0);

export async function openWidget(settings: GrindSettings): Promise<Window | null> {
  const pip = pipApi();
  const scale = settings.overlay.scale || 1;
  const width = Math.round(widthOf(settings) * scale);
  const height = Math.round(({ slim: 420, compact: 185, standard: 640, detailed: 785, rail: 550, big: 380 }[settings.overlay.layout] ?? 490) * scale);
  const win = pip?.requestWindow
    ? await pip.requestWindow({ width, height })
    : window.open("", ROOT, `popup,width=${width},height=${height}`);
  if (!win) return null;
  const doc = win.document;
  doc.head.replaceChildren();
  doc.body.replaceChildren();
  doc.title = OVERLAY_TITLE;
  for (const node of document.querySelectorAll<HTMLLinkElement | HTMLStyleElement>('link[rel="stylesheet"], style')) {
    if (node instanceof HTMLLinkElement) {
      // about:blank windows can stall when loading the same stylesheets
      // again. Reuse the already parsed, same-origin rules synchronously.
      if (node.sheet && new URL(node.href).origin === location.origin) {
        try {
          const copy = doc.createElement("style");
          copy.media = node.media;
          copy.textContent = Array.from(node.sheet.cssRules, r => r.cssText).join("\n");
          doc.head.append(copy);
          continue;
        } catch { /* redirected cross-origin sheet: load the link below */ }
      }
      const link = doc.createElement("link");
      link.rel = "stylesheet";
      link.href = node.href;
      doc.head.append(link);
    } else doc.head.append(node.cloneNode(true));
  }
  const style = doc.createElement("style");
  style.textContent = `html,body{margin:0;padding:0;width:100%;height:100%;min-width:0;background:#16140f;overflow:hidden;scrollbar-gutter:auto!important}#${ROOT}{height:100%;overflow-y:auto;scrollbar-width:none;scrollbar-gutter:auto!important}#${ROOT}>.ov{min-height:0}`;
  doc.head.append(style);
  const root = doc.createElement("div");
  root.id = ROOT;
  doc.body.append(root);
  return win;
}

/** The card, sized to the window: drag its edges to make it larger or smaller. */
export function GrindWidget({ win, live, settings, command, notice = null, toggleSound }: {
  win: Window; live: Live; settings: GrindSettings; command(action: "toggle" | "end"): void;
  /** A short warning over the card (the mouse over the message box). */
  notice?: string | null;
  toggleSound(): void;
}) {
  const { language } = usePreferences();
  setTextLanguage(language as Lang);
  const card = useRef<HTMLDivElement>(null);
  const width = widthOf(settings);
  const [scale, setScale] = useState(settings.overlay.scale || 1);
  useEffect(() => {
    const fit = () => setScale(Math.min(2.4, Math.max(0.8, win.innerWidth / width)));
    fit();
    win.addEventListener("resize", fit);
    return () => win.removeEventListener("resize", fit);
  }, [win, width]);
  // Match the desktop overlay's content height. Some browsers restrict
  // resizing PiP outside user gestures, so the root is still scrollable.
  useEffect(() => {
    const el = card.current;
    if (!el) return;
    let last = 0;
    const fit = () => {
      if (win.closed || !el.isConnected) return;
      const h = Math.ceil(el.getBoundingClientRect().height + (el.previousElementSibling?.getBoundingClientRect().height ?? 0));
      if (h < 100 || h === last) return;
      last = h;
      const change = h - win.innerHeight;
      if (Math.abs(change) > 1) {
        try { win.resizeBy(0, change); } catch { /* user can still resize manually */ }
      }
    };
    const observer = new ResizeObserver(fit);
    observer.observe(el);
    fit();
    return () => observer.disconnect();
  }, [win, notice, !!live.runs.length]);
  const root = win.document.getElementById(ROOT);
  return root ? createPortal(<>
    {notice && <div className="ov-prompt warn" role="alert" style={{ fontSize: `${12 * scale}px`, padding: ".4em .8em", background: "#5a2a12", color: "#ffd9a0" }}>⚠ {notice}</div>}
    <OverlayCard cardRef={card} live={live} settings={settings} scale={scale} command={command} voice={false}
      grip={<Switches settings={settings} toggle={toggleSound} />} />
  </>, root) : null;
}
