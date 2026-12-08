// 小组件 of 网页读屏: the client's overlay card in an always-on-top Picture-in-Picture window
// (Chrome / Edge), or a small popup elsewhere. It is rendered through a portal from the page,
// so it lives exactly as long as the page's recording and shares its state.
import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { OverlayCard } from "../../desktop/overlay-card";
import type { GrindSettings, Live } from "../../desktop/grind";
import { setTextLanguage, type Lang } from "../../desktop/i18n";
import { usePreferences } from "../providers";
import { BuffStrip } from "./grind-screen";
import type { BuffView } from "../lib/grind-buffs";

type PipApi = { requestWindow(options: { width: number; height: number }): Promise<Window> };
const pipApi = () => (window as unknown as { documentPictureInPicture?: PipApi }).documentPictureInPicture;

const ROOT = "grind-widget";

/** Opens the widget window and gives it the page's styles; null when the browser refused. */
export async function openWidget(): Promise<Window | null> {
  const pip = pipApi();
  const win = pip?.requestWindow
    ? await pip.requestWindow({ width: 300, height: 580 })
    : window.open("", ROOT, "popup,width=300,height=600");
  if (!win) return null;
  const doc = win.document;
  doc.title = "一根蕉·蕉记";
  doc.head.replaceChildren();
  doc.body.replaceChildren();
  // The card's own pictures (brand.svg) are relative to the client's folder: here, the site's images.
  const base = doc.createElement("base");
  base.href = new URL("/web/img/", location.href).href;
  doc.head.append(base);
  for (const node of document.querySelectorAll<HTMLLinkElement | HTMLStyleElement>('link[rel="stylesheet"], style')) {
    if (node instanceof HTMLLinkElement) {
      const link = doc.createElement("link");
      link.rel = "stylesheet";
      link.href = node.href;
      doc.head.append(link);
    } else doc.head.append(node.cloneNode(true));
  }
  const style = doc.createElement("style");
  style.textContent = `html,body{margin:0;height:100%;background:#16140f;overflow:hidden}#${ROOT}{height:100%;overflow-y:auto;scrollbar-width:none}#${ROOT}>.ov{border-radius:0;border:0;min-height:100%}`;
  doc.head.append(style);
  const root = doc.createElement("div");
  root.id = ROOT;
  doc.body.append(root);
  return win;
}

/** The card, sized to the window: drag its edges to make it larger or smaller. */
export function GrindWidget({ win, live, settings, command, notice = null, buffs = [] }: {
  win: Window; live: Live; settings: GrindSettings; command(action: "toggle" | "end"): void;
  /** A short warning over the card (the mouse over the message box). */
  notice?: string | null;
  /** The buff tray as read (網頁讀屏): shown over the card. */
  buffs?: BuffView[];
}) {
  const { language } = usePreferences();
  setTextLanguage(language as Lang);
  const [scale, setScale] = useState(1);
  useEffect(() => {
    const fit = () => setScale(Math.min(2.4, Math.max(0.8, win.innerWidth / 270)));
    fit();
    win.addEventListener("resize", fit);
    return () => win.removeEventListener("resize", fit);
  }, [win]);
  const root = win.document.getElementById(ROOT);
  return root ? createPortal(<>
    {notice && <div className="ov-prompt warn" role="alert" style={{ fontSize: `${12 * scale}px`, padding: ".4em .8em", background: "#5a2a12", color: "#ffd9a0" }}>⚠ {notice}</div>}
    <OverlayCard live={live} settings={settings} scale={scale} command={command} title={language === "en" ? "Banana · Jiaoji" : "一根蕉·蕉记"}
      buffs={buffs.length > 0 ? <section className="ov-sec grind-widget-buffs"><BuffStrip buffs={buffs} big /></section> : undefined} />
  </>, root) : null;
}
