// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
/* The island's animated graphics and motion, shared by the widget (mac_widget.html) and the Personalization pane's previews
   (personalization_preview.js) so what the pane shows is what the island does. Colours are Vibe Play's (the state colours of the island).

     IslandFx.KINDS                                 the activity graphics, in the order the pane offers them
     IslandFx.activity(kind)                        a 18 x 18 graphic: set its `data-mode` to "idle", "running" or "waiting"
     IslandFx.decorateRow(row, phase, fx, flash)    the row effects (shimmer, breathing glow, completion flash) as a layer inside a row
     IslandFx.enter(rows, offset)                   the staggered entrance of rows (`offset`: rows' worth of delay before the first)
     IslandFx.tick(element)                         the tick-over of a number or an age that just changed
     IslandFx.motion(kind, speed, dflt)             how the island opens and closes: { dur (s), curve, fade (s), instant }
     IslandFx.SPEED(s)                              sets the speed factor (0.5 .. 2) every animation here is divided by, on an element

   The graphics are Open Island's `UnifiedBars` (the bars: its geometry, its running wave and its waiting pulse) and seven of Vibe Play's own.
   Only transforms and opacity move, and nothing runs while a graphic is idle, the window is hidden or the user wants no motion. */
const IslandFx = (function () {
  "use strict";

  const KINDS = ["bars", "waveform", "pulseRing", "orbit", "spinner", "typing", "comet", "scanline"];

  const CSS = `
.fx-act{position:relative;display:block;width:18px;height:18px;flex:none;--fx-c:#2fd28b;contain:layout style}
.fx-act[data-mode=idle]{--fx-c:rgba(235,235,245,.5)}
.fx-act[data-mode=waiting]{--fx-c:#ffb02e}
.fx-act i{position:absolute;display:block;box-sizing:border-box}
@keyframes fx-breathe{0%,100%{opacity:.55}50%{opacity:1}}
@keyframes fx-spin{to{transform:rotate(360deg)}}
@keyframes fx-swing{from{transform:rotate(-40deg)}to{transform:rotate(40deg)}}
/* bars: Open Island's UnifiedBars (24 pt box scaled to 18): three bars, a wave while running, the outer two pulsing while waiting */
.fx-bars i{top:50%;width:1.875px;border-radius:1px;background:var(--fx-c);transform:scaleY(var(--id))}
.fx-bars i:nth-child(1){left:3.94px;height:9px;margin-top:-4.5px;--id:.25;--lo:.333;--wt:.833;--dl:0s;--wd:0s}
.fx-bars i:nth-child(2){left:8.06px;height:10.5px;margin-top:-5.25px;--id:.357;--lo:.4286;--wt:0;--dl:.15s;--wd:0s}
.fx-bars i:nth-child(3){left:12.19px;height:7.5px;margin-top:-3.75px;--id:.3;--lo:.4;--wt:1;--dl:.3s;--wd:.9s}
.fx-act[data-mode=running] .fx-bars i{animation:fx-wave calc(.9s / var(--spd,1)) ease-in-out infinite;animation-delay:calc(var(--dl) / var(--spd,1))}
@keyframes fx-wave{0%,100%{transform:scaleY(var(--lo))}50%{transform:scaleY(1)}}
.fx-act[data-mode=waiting] .fx-bars i{transform:scaleY(var(--wt));animation:fx-breathe calc(1.8s / var(--spd,1)) ease-in-out infinite;animation-delay:calc(var(--wd) / var(--spd,1))}
.fx-act[data-mode=waiting] .fx-bars i:nth-child(2){opacity:0;animation:none}
/* waveform: seven thin bars, a travelling wave while running, a slow low swell while waiting */
.fx-wave i{top:50%;left:calc(1.2px + var(--i) * 2.35px);width:1.5px;height:14px;margin-top:-7px;border-radius:1px;background:var(--fx-c);transform:scaleY(.14);opacity:.7}
.fx-act[data-mode=running] .fx-wave i{opacity:1;animation:fx-wv calc(.85s / var(--spd,1)) ease-in-out infinite;animation-delay:calc(var(--i) * -.11s / var(--spd,1))}
@keyframes fx-wv{0%,100%{transform:scaleY(.16)}50%{transform:scaleY(calc(.3 + .7 * var(--e)))}}
.fx-act[data-mode=waiting] .fx-wave i{opacity:1;animation:fx-wv2 calc(1.7s / var(--spd,1)) ease-in-out infinite;animation-delay:calc(var(--i) * -.2s / var(--spd,1))}
@keyframes fx-wv2{0%,100%{transform:scaleY(.14)}50%{transform:scaleY(calc(.15 + .35 * var(--e)))}}
/* pulse ring: a core and rings that spread out from it */
.fx-ring i:nth-child(1){left:6.5px;top:6.5px;width:5px;height:5px;border-radius:50%;background:var(--fx-c)}
.fx-ring i:nth-child(n+2){inset:1px;border-radius:50%;border:1.5px solid var(--fx-c);opacity:0;transform:scale(.4)}
.fx-act[data-mode=idle] .fx-ring i:nth-child(2){opacity:.3;transform:scale(.75)}
.fx-act[data-mode=running] .fx-ring i:nth-child(n+2){animation:fx-ring calc(1.5s / var(--spd,1)) cubic-bezier(.2,.6,.3,1) infinite}
.fx-act[data-mode=running] .fx-ring i:nth-child(3){animation-delay:calc(.75s / var(--spd,1))}
.fx-act[data-mode=waiting] .fx-ring i:nth-child(n+2){animation:fx-ring calc(1s / var(--spd,1)) cubic-bezier(.2,.6,.3,1) infinite}
.fx-act[data-mode=waiting] .fx-ring i:nth-child(3){animation-delay:calc(.5s / var(--spd,1))}
.fx-act[data-mode=waiting] .fx-ring i:nth-child(1){animation:fx-breathe calc(1s / var(--spd,1)) ease-in-out infinite}
@keyframes fx-ring{0%{transform:scale(.35);opacity:.85}100%{transform:scale(1.15);opacity:0}}
/* orbit: three dots round a centre (a swing to and fro while waiting) */
.fx-orbit .o{inset:0}
.fx-orbit .d{left:7.3px;top:7.3px;width:3.4px;height:3.4px;border-radius:50%;background:var(--fx-c);transform:rotate(var(--a)) translateY(-6.2px)}
.fx-orbit .d:nth-child(2){opacity:.65} .fx-orbit .d:nth-child(3){opacity:.35}
.fx-act[data-mode=idle] .fx-orbit .d{opacity:.5}
.fx-act[data-mode=running] .fx-orbit .o{animation:fx-spin calc(1.5s / var(--spd,1)) linear infinite}
.fx-act[data-mode=waiting] .fx-orbit .o{animation:fx-swing calc(1.8s / var(--spd,1)) ease-in-out infinite alternate}
/* spinner: an arc going round */
.fx-spin i{inset:2px;border-radius:50%;border:2px solid color-mix(in srgb,var(--fx-c) 25%,transparent);border-top-color:var(--fx-c)}
.fx-act[data-mode=idle] .fx-spin i{opacity:.6}
.fx-act[data-mode=running] .fx-spin i{animation:fx-spin calc(.8s / var(--spd,1)) linear infinite}
.fx-act[data-mode=waiting] .fx-spin i{animation:fx-breathe calc(1.4s / var(--spd,1)) ease-in-out infinite}
/* typing dots: three dots hopping one after the other (fading in turn while waiting) */
.fx-type i{top:7.3px;left:calc(2.3px + var(--i) * 5.4px);width:3.4px;height:3.4px;border-radius:50%;background:var(--fx-c)}
.fx-act[data-mode=idle] .fx-type i{opacity:.4}
.fx-act[data-mode=running] .fx-type i{animation:fx-hop calc(.9s / var(--spd,1)) ease-in-out infinite;animation-delay:calc(var(--i) * .12s / var(--spd,1))}
@keyframes fx-hop{0%,60%,100%{transform:translateY(0)}30%{transform:translateY(-3.4px)}}
.fx-act[data-mode=waiting] .fx-type i{animation:fx-seq calc(1.5s / var(--spd,1)) ease-in-out infinite;animation-delay:calc(var(--i) * .25s / var(--spd,1))}
@keyframes fx-seq{0%,100%{opacity:.25}40%{opacity:1}}
/* comet: a bright head with a tail that fades behind it, going round the edge */
.fx-comet .w{inset:0}
.fx-comet .t{inset:1.5px;border-radius:50%;background:conic-gradient(from 0deg,transparent 0deg,transparent 140deg,var(--fx-c) 360deg);-webkit-mask:radial-gradient(farthest-side,transparent calc(100% - 2.2px),#000 calc(100% - 2px));mask:radial-gradient(farthest-side,transparent calc(100% - 2.2px),#000 calc(100% - 2px))}
.fx-comet .h{left:7.2px;top:.2px;width:3.6px;height:3.6px;border-radius:50%;background:var(--fx-c);box-shadow:0 0 5px var(--fx-c)}
.fx-act[data-mode=idle] .fx-comet .w{opacity:.45}
.fx-act[data-mode=running] .fx-comet .w{animation:fx-spin calc(1.1s / var(--spd,1)) linear infinite}
.fx-act[data-mode=waiting] .fx-comet .w{animation:fx-swing calc(1.6s / var(--spd,1)) ease-in-out infinite alternate}
/* scanline: a light line sweeping a small screen */
.fx-scan .f{inset:2px;border-radius:4px;border:1.2px solid color-mix(in srgb,var(--fx-c) 45%,transparent)}
.fx-scan .l{left:4px;right:4px;top:8.2px;height:1.6px;border-radius:1px;background:var(--fx-c);box-shadow:0 0 5px var(--fx-c)}
.fx-act[data-mode=idle] .fx-scan .l{opacity:.5}
.fx-act[data-mode=running] .fx-scan .l{animation:fx-scan calc(.7s / var(--spd,1)) ease-in-out infinite alternate}
@keyframes fx-scan{from{transform:translateY(-4.5px)}to{transform:translateY(4.5px)}}
.fx-act[data-mode=waiting] .fx-scan .l{animation:fx-breathe calc(1.2s / var(--spd,1)) ease-in-out infinite}

/* row effects: a layer over the row's own content, under the pointer */
.fx-row{position:relative}
.fx-ov{position:absolute;inset:0;overflow:hidden;pointer-events:none}
.fx-ov i{position:absolute;display:block}
.fx-ov .sh{top:0;bottom:0;left:0;width:45%;background:linear-gradient(100deg,transparent,rgba(47,210,139,.13),transparent);transform:translateX(-120%);animation:fx-shim calc(2.6s / var(--spd,1)) ease-in-out infinite}
@keyframes fx-shim{0%{transform:translateX(-120%)}70%,100%{transform:translateX(330%)}}
.fx-ov .bg{inset:0;box-shadow:inset 0 0 26px rgba(255,176,46,.3);opacity:.15;animation:fx-glow calc(2.6s / var(--spd,1)) ease-in-out infinite}
@keyframes fx-glow{0%,100%{opacity:.15}50%{opacity:1}}
.fx-ov .fl{inset:0;background:rgba(141,255,184,.2);opacity:0;animation:fx-flash calc(1s / var(--spd,1)) ease-out 1 both}
@keyframes fx-flash{0%{opacity:1}100%{opacity:0}}
.fx-in{animation:fx-rowin calc(.38s / var(--spd,1)) cubic-bezier(.2,.8,.2,1) both;animation-delay:calc(var(--i,0) * 55ms / var(--spd,1))}
@keyframes fx-rowin{from{opacity:0;transform:translateY(-9px)}to{opacity:1;transform:none}}
.fx-tick{animation:fx-tk calc(.32s / var(--spd,1)) cubic-bezier(.2,.8,.2,1) both}
@keyframes fx-tk{from{opacity:0;transform:translateY(-5px)}to{opacity:1;transform:none}}

/* no motion: the user asked for none, the system asks for none, or nobody can see it */
.fx-still .fx-act *,.fx-still .fx-ov *,.fx-still .fx-in,.fx-still .fx-tick,.fx-still.fx-in,.fx-still.fx-tick{animation:none!important}
.fx-still .fx-ov .fl{opacity:0}
html.fx-paused .fx-act *,html.fx-paused .fx-ov *{animation-play-state:paused!important}
@media (prefers-reduced-motion:reduce){.fx-act *,.fx-ov *,.fx-in,.fx-tick{animation:none!important}.fx-ov .fl{opacity:0}}
`;
  (function () { const s = document.createElement("style"); s.textContent = CSS; document.head.append(s); })();
  // nothing moves in a window nobody sees (a hidden island window, another tab of the settings)
  const pause = () => document.documentElement.classList.toggle("fx-paused", document.hidden);
  document.addEventListener("visibilitychange", pause); pause();

  const mk = (cls, ...kids) => { const e = document.createElement("i"); if (cls) e.className = cls; for (const k of kids) e.append(k); return e; };
  const indexed = (n, extra) => Array.from({ length: n }, (_, i) => { const e = mk(); e.style.setProperty("--i", i); if (extra) extra(e, i); return e; });
  const ENVELOPE = [0.55, 0.8, 1, 0.7, 0.95, 0.6, 0.45];

  function activity(kind) {
    const box = document.createElement("span"); box.className = "fx-act"; box.dataset.mode = "idle"; box.dataset.kind = kind; box.setAttribute("aria-hidden", "true");
    const inner = (cls, ...kids) => { const w = document.createElement("span"); w.className = cls; w.style.cssText = "position:absolute;inset:0;display:block"; w.append(...kids); return w; };
    switch (kind) {
      case "bars": box.append(inner("fx-bars", mk(), mk(), mk())); break;
      case "waveform": box.append(inner("fx-wave", ...indexed(7, (e, i) => e.style.setProperty("--e", ENVELOPE[i])))); break;
      case "pulseRing": box.append(inner("fx-ring", mk(), mk(), mk())); break;
      case "orbit": box.append(inner("fx-orbit", mk("o", ...[0, 120, 240].map(a => { const d = mk("d"); d.style.setProperty("--a", a + "deg"); return d; })))); break;
      case "spinner": box.append(inner("fx-spin", mk())); break;
      case "typing": box.append(inner("fx-type", ...indexed(3))); break;
      case "comet": box.append(inner("fx-comet", mk("w", mk("t"), mk("h")))); break;
      case "scanline": box.append(inner("fx-scan", mk("f"), mk("l"))); break;
      default: return null;
    }
    return box;
  }

  /* The row effects as one layer inside the row. `phase`: running | approval | question | completed | ...; `fx`: the island's `fx`
     (shimmer, needsGlow); `flash`: a row that has just finished. The layer is rebuilt only when what it shows changes. */
  function decorateRow(row, phase, fx, flash) {
    const shim = !!fx.shimmer && phase === "running", glow = !!fx.needsGlow && (phase === "approval" || phase === "question" || phase === "answer");
    const key = (shim ? "s" : "") + (glow ? "g" : "") + (flash ? "f" : "");
    const old = row.querySelector(":scope > .fx-ov");
    if (old && old.dataset.k === key) return;
    if (old) old.remove();
    row.classList.add("fx-row");
    if (!key) return;
    const ov = document.createElement("span"); ov.className = "fx-ov"; ov.dataset.k = key;
    if (shim) ov.append(mk("sh"));
    if (glow) ov.append(mk("bg"));
    if (flash) ov.append(mk("fl"));
    row.prepend(ov);
  }

  /* rows come in one after the other; the class goes once each has finished, so a later re-render does not replay it */
  function enter(rows, offset) {
    rows.forEach((r, i) => {
      r.style.setProperty("--i", Math.min(i, 8) + (offset || 0)); r.classList.add("fx-in");
      r.addEventListener("animationend", function done(e) { if (e.target !== r) return; r.classList.remove("fx-in"); r.removeEventListener("animationend", done); });
    });
  }
  function tick(el) { el.classList.remove("fx-tick"); void el.offsetWidth; el.classList.add("fx-tick"); el.addEventListener("animationend", () => el.classList.remove("fx-tick"), { once: true }); }

  /* the step response of a spring (mass 1) as a CSS `linear()`: how far along it is, sampled until it has settled */
  function spring(k, c) {
    const pts = []; let x = 0, v = 0, t = 0, still = 0; const dt = 1 / 240;
    while (t < 3 && still < 30) {
      const a = k * (1 - x) - c * v; v += a * dt; x += v * dt; t += dt;
      still = Math.abs(1 - x) < 0.002 && Math.abs(v) < 0.01 ? still + 1 : 0;
      pts.push(x);
    }
    const n = 28, out = [0];
    for (let i = 1; i < n; i++) out.push(+pts[Math.min(pts.length - 1, Math.round(i * (pts.length - 1) / (n - 1)))].toFixed(4));
    out.push(1);
    return { css: "linear(" + out.join(",") + ")", dur: +Math.max(0.35, t).toFixed(2) };
  }
  const BOUNCY = spring(240, 15);

  /* `dflt`: { dur, curve } of the platform's own spring (the page knows it); `speed`: 0.5 .. 2 */
  function motion(kind, speed, dflt) {
    const s = Math.min(2, Math.max(0.5, speed || 1));
    switch (kind) {
      case "smooth": return { dur: 0.45 / s, curve: "cubic-bezier(.4,0,.2,1)" };
      case "bouncy": return { dur: BOUNCY.dur / s, curve: BOUNCY.css };
      case "fade": return { dur: 0, curve: "linear", fade: 0.3 / s };
      case "instant": return { dur: 0, curve: "linear", instant: true };
      default: return { dur: dflt.dur / s, curve: dflt.curve };
    }
  }

  const SPEED = (el, s) => el.style.setProperty("--spd", String(Math.min(2, Math.max(0.5, s || 1))));

  return { KINDS, activity, decorateRow, enter, tick, motion, SPEED };
})();
