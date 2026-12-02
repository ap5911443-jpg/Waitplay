// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
/* The drawings of Settings > Personalization (Open Island's v6 `AppearanceSettingsPane`): the closed island in its three states, the opened
   session list with made-up sessions, and the small picture on each choice card. Shapes, sizes and layout are Open Island's; the colours
   are Vibe Play's (the notch's black, the state colours of the island, the blue companion drawn by mascot.js).

   The page builds the pane and keeps the choices (settings.html); this file only draws what it is handed:

     const pill = PersonalizationPreview.closedPill();        pill.el  /  pill.update({ layout, mode, centerLabel, rightSlot, background, mascot })
     const list = PersonalizationPreview.sessionList();       list.el  /  list.update({ profile, background, indicator, group, sort, threshold })
     PersonalizationPreview.icon("rightSlot", "count")        the picture on a choice card

   Texts are plain English: the page's language layer (i18n.js) translates whatever lands in the DOM. */
const PersonalizationPreview = (function () {
  "use strict";

  /* what Open Island's `IslandAppearancePreferences` start as in Vibe Play (island_prefs.rs `Appearance::default`); a page test keeps
     this line equal to the Rust defaults, so "Restore defaults" cannot drift from them */
  const APPEARANCE_DEFAULTS = {"rightSlot":"none","centerLabel":"off","usageDisplay":"compact","stateIndicator":"animatedDot","sessionGroup":"none","sessionSort":"attention","completedStaleThreshold":"fiveMinutes","background":"graphite","activityIdle":"none","activityRunning":"none","activityWaiting":"none","glow":"subtle","openAnimation":"spring","cardTransition":"blur","animationSpeed":100,"dotPulse":true,"rowShimmer":false,"needsGlow":false,"completionFlash":false,"rowStagger":false,"tickNumbers":false};

  const MAC = /Macintosh|Mac OS X/.test(navigator.userAgent);
  const MONO = 'ui-monospace, "SF Mono", Menlo, Consolas, "Cascadia Mono", monospace';
  const FILL = { graphite: "#0d0d10", black: "#000" };   // the island's fill: graphite, or the camera notch's own black
  const TINT = { approval: "#ffb02e", answer: "#ffb02e", running: "#2fd28b", done: "#8dffb8", idle: "#6b6b70" };  // the island's state colours
  const RIM = { idle: "rgba(255,255,255,.1)", running: "rgba(47,210,139,.6)", waiting: "rgba(255,176,46,.6)" };
  const CLAUDE = "#d97742", CODEX = "#4aa3df";   // `Tool.brand_color`
  const NOTCH_W = 180, PILL_H = 32;              // the hardware notch drawn behind the MacBook pill, and the pill's height

  const CSS = `
.pp-sec .note{margin:0 2px 10px}
.pp-part{font-size:17px;font-weight:600;margin:0 0 16px 2px}
.pp-box>*+*{margin-top:20px}
.pp-grid{display:grid;gap:12px}
.pp-profiles{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:12px}
.pp-prof{display:flex;align-items:center;gap:12px;padding:14px;text-align:left;border-radius:14px;border:1px solid var(--sep);background:var(--card);min-width:0}
.pp-prof:hover{background:var(--hover)}
.pp-prof[aria-checked="true"]{outline:2px solid var(--ink);outline-offset:-1px}
.pp-prof .pp-pico{width:36px;height:36px;border-radius:9px;background:var(--pill-bg);display:grid;place-items:center;flex:none}
.pp-prof .pp-pico svg{width:19px;height:19px;fill:none;stroke:var(--label);stroke-width:1.5;stroke-linecap:round;stroke-linejoin:round}
.pp-prof .pp-ptx{flex:1;min-width:0}
.pp-prof .pp-pt{font-size:14px;font-weight:600}
.pp-prof .pp-pn{font-size:12px;color:var(--label2);margin-top:2px}
.pp-prof .pp-ck{width:18px;height:18px;border-radius:50%;background:var(--ink);color:var(--on-ink);display:none;place-items:center;flex:none}
.pp-prof[aria-checked="true"] .pp-ck{display:grid}
.pp-ck svg{width:11px;height:11px;fill:none;stroke:currentColor;stroke-width:2;stroke-linecap:round;stroke-linejoin:round}
.pp-opt{display:flex;flex-direction:column;gap:10px;padding:12px;border-radius:14px;border:1px solid var(--sep);background:var(--card);text-align:center;min-width:0}
.pp-opt:hover{background:var(--hover)}
.pp-opt[aria-checked="true"]{outline:2px solid var(--ink);outline-offset:-1px}
.pp-opt .pp-ico{height:56px;border-radius:10px;background:#16161c;display:grid;place-items:center;overflow:hidden;color:#f4f2ea}
.pp-opt .pp-t{font-size:12.5px;font-weight:500;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.pp-opt.dim .pp-ico{opacity:.4}
.pp-sw{display:grid;grid-template-columns:repeat(auto-fill,minmax(112px,1fr));gap:12px}

/* the stage: a desktop wallpaper in Vibe Play's blue, with the island on it */
.pp-stage{position:relative;border-radius:16px;overflow:hidden;border:1px solid rgba(255,255,255,.1);background:linear-gradient(135deg,#17304d 0%,#1d5a86 55%,#3d8fc4 100%);color:#fff}
.pp-stage::before{content:"";position:absolute;inset:0;background:linear-gradient(180deg,rgba(0,0,0,.1),rgba(0,0,0,.3));pointer-events:none}
.pp-stage>*{position:relative}
.pp-stage.n{padding:16px 18px 18px;display:flex;flex-direction:column;align-items:center;gap:14px}
.pp-stage.l{padding:20px 18px 28px}
.pp-chips{display:flex;gap:10px;align-self:flex-start;flex-wrap:wrap}
.pp-chip{border:0;border-radius:999px;padding:5px 10px;font:500 10.5px/1.2 ${MONO};white-space:nowrap;background:rgba(255,255,255,.1);color:rgba(255,255,255,.78)}
.pp-chip:hover{background:rgba(255,255,255,.18)}
.pp-chip[aria-checked="true"]{background:#fff;color:#0d0d10}

/* the closed island: flat top, rounded bottom (V6ClosedPillShape); on a MacBook the camera notch is drawn behind it */
.pp-closed{position:relative;height:${PILL_H}px;width:100%;display:flex;justify-content:center}
.pp-hw{position:absolute;top:0;left:50%;width:${NOTCH_W}px;height:${PILL_H}px;margin-left:${-NOTCH_W / 2}px;background:#000;border-radius:0 0 ${PILL_H / 2}px ${PILL_H / 2}px;display:none}
.pp-closed[data-layout=macbook] .pp-hw{display:block}
.pp-pill{position:relative;flex:none;height:${PILL_H}px;border-radius:0 0 ${PILL_H / 2}px ${PILL_H / 2}px;background:var(--pp-fill,#0d0d10);display:flex;align-items:center;padding:0 ${PILL_H / 2}px;overflow:hidden;color:#fff;
  box-shadow:inset 1px 0 0 var(--pp-rim),inset -1px 0 0 var(--pp-rim),inset 0 -1px 0 var(--pp-rim),0 6px 14px -7px var(--pp-rim);
  transition:width .45s cubic-bezier(.4,0,.2,1),background-color .3s ease,box-shadow .45s ease}
.pp-glyph{position:relative;width:24px;height:24px;flex:none}
.pp-glyph>*{position:absolute;inset:0}
.pp-glyph img{width:100%;height:100%;border-radius:24%;display:block}
.pp-spacer{flex:1;min-width:6px}
.pp-label{margin-left:6px;font:500 11.5px/1 ${MONO};white-space:nowrap;color:#fff}
.pp-label:empty{display:none}
.pp-right{display:inline-flex;align-items:center;flex:none}
.pp-count{font:600 11px/1 ${MONO};color:rgba(255,255,255,.72)}
.pp-tiles{display:flex;flex-direction:column;align-items:center;gap:2px}
.pp-tiles>div{display:flex;gap:2px}
.pp-tiles i{display:block;width:8px;height:8px;border-radius:1.5px}
.pp-tiles i.w{animation:pp-pulse 1.4s ease-in-out infinite}
@keyframes pp-pulse{0%,100%{opacity:1}50%{opacity:.35}}

/* the opened island with the session list */
.pp-panel{position:relative;margin:0 auto;background:var(--pp-fill,#0d0d10);color:#fff;box-shadow:0 12px 22px rgba(0,0,0,.36);overflow:visible}
.pp-panel[data-profile=pill]{width:min(560px,100%);border-radius:0 0 22px 22px}
.pp-panel[data-profile=notch]{width:min(516px,calc(100% - 44px));border-radius:0 0 22px 22px}
.pp-panel[data-profile=notch]::before,.pp-panel[data-profile=notch]::after{content:"";position:absolute;top:0;width:22px;height:22px;pointer-events:none}
.pp-panel[data-profile=notch]::before{right:100%;background:radial-gradient(circle farthest-side at 0 100%,transparent 97%,var(--pp-fill,#0d0d10) 100%)}
.pp-panel[data-profile=notch]::after{left:100%;background:radial-gradient(circle farthest-side at 100% 100%,transparent 97%,var(--pp-fill,#0d0d10) 100%)}
.pp-clip{border-radius:inherit;overflow:hidden}
.pp-panel[data-profile=notch] .pp-clip{--in:24px}
.pp-panel[data-profile=pill] .pp-clip{--in:16px}
.pp-head{display:flex;align-items:center;gap:6px;height:42px;padding:0 var(--in);border-bottom:1px solid rgba(255,255,255,.05)}
.pp-head .pp-glyph{width:24px;height:24px}
.pp-eyebrow{font:600 10.5px/1 ${MONO};letter-spacing:.13em;text-transform:uppercase;color:rgba(255,255,255,.55);white-space:nowrap}
.pp-metrics{display:flex;align-items:center;gap:6px;font:600 10.5px/1 ${MONO};color:rgba(255,255,255,.48);white-space:nowrap;min-width:0;overflow:hidden}
.pp-metrics span{display:inline-flex;align-items:center;gap:4px}
.pp-metrics i{width:5.5px;height:5.5px;border-radius:50%;display:block}
.pp-metrics .tot{color:rgba(255,255,255,.34)}
.pp-gear{margin-left:auto;width:22px;height:22px;border-radius:50%;background:rgba(255,255,255,.08);display:grid;place-items:center;flex:none}
.pp-gear svg,.pp-chev svg{width:12px;height:12px;fill:none;stroke:currentColor;stroke-width:1.6;stroke-linecap:round;stroke-linejoin:round}
.pp-gear{color:rgba(255,255,255,.62)}
.pp-foot{height:10px;border-top:1px solid rgba(255,255,255,.05)}
.pp-sh{display:flex;align-items:center;gap:8px;padding:9px var(--in) 6px;border-top:1px solid rgba(255,255,255,.05);font:600 10.5px/1 ${MONO};letter-spacing:.04em;text-transform:uppercase;color:rgba(255,255,255,.7)}
.pp-sh i{width:7px;height:7px;border-radius:50%;display:block}
.pp-sh b{font-weight:500;color:rgba(255,255,255,.4)}
.pp-row{position:relative;border-top:1px solid rgba(255,255,255,.04);--tc:#6b6b70}
.pp-row[data-phase=idle]{opacity:.74}
.pp-r1{display:flex;align-items:center;gap:10px;padding:11px var(--in);min-width:0}
.pp-row[data-ind=bar] .pp-r1{padding-left:max(28px,var(--in))}
.pp-row[data-ind=tint] .pp-r1{background:color-mix(in srgb,var(--tc) 4.5%,transparent)}
.pp-row[data-ind=tint][data-phase=idle] .pp-r1{background:color-mix(in srgb,var(--tc) 1.5%,transparent)}
.pp-bar{position:absolute;left:14px;top:8px;bottom:8px;width:3px;border-radius:999px;background:var(--tc)}
.pp-ind{width:20px;height:20px;flex:none;display:grid;place-items:center;color:var(--tc)}
.pp-dot{width:9px;height:9px;border-radius:50%;background:var(--tc);box-shadow:0 0 5px color-mix(in srgb,var(--tc) 44%,transparent)}
.pp-row[data-phase=idle] .pp-dot{box-shadow:none}
.pp-row[data-phase=running] .pp-dot{animation:pp-pulse 1.4s ease-in-out infinite}
.pp-gl{display:flex;align-items:center;gap:2px;height:14px}
.pp-gl i{display:block;width:2.5px;border-radius:2px;background:var(--tc)}
.pp-row[data-phase=running] .pp-gl i{animation:pp-eq 1.1s ease-in-out infinite}
.pp-row[data-phase=running] .pp-gl i:nth-child(2){animation-delay:.18s}.pp-row[data-phase=running] .pp-gl i:nth-child(3){animation-delay:.36s}
@keyframes pp-eq{0%,100%{height:4px}50%{height:12px}}
.pp-ind svg{width:14px;height:14px;fill:none;stroke:currentColor;stroke-width:1.7;stroke-linecap:round;stroke-linejoin:round}
.pp-tx{flex:1;min-width:0}
.pp-title{font-size:13px;font-weight:500;line-height:17px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;color:rgba(255,255,255,.7)}
.pp-title b{font-weight:600;color:rgba(255,255,255,.92)}
.pp-row[data-ind=tint]:not([data-phase=idle]) .pp-title b{color:var(--tc)}
.pp-row[data-phase=idle] .pp-title b{color:rgba(255,255,255,.72)}
.pp-title u{text-decoration:none;color:rgba(255,255,255,.55)}
.pp-title s{text-decoration:none;color:rgba(255,255,255,.22)}
.pp-prompt{margin-top:3px;font-size:11.5px;line-height:14px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;color:rgba(255,255,255,.52)}
.pp-row[data-phase=idle] .pp-prompt{color:rgba(255,255,255,.34)}
.pp-side{display:flex;align-items:center;gap:6px;flex:none}
.pp-agent{font:600 10.5px/1 ${MONO};padding:4px 8px;border-radius:999px;white-space:nowrap;color:var(--ac);background:color-mix(in srgb,var(--ac) 13%,transparent);box-shadow:inset 0 0 0 1px color-mix(in srgb,var(--ac) 35%,transparent)}
.pp-term{font:500 10.5px/1 ${MONO};padding:4px 8px;border-radius:999px;white-space:nowrap;color:rgba(255,255,255,.7);background:rgba(255,255,255,.06)}
.pp-age{font:500 10.5px/1 ${MONO};min-width:30px;text-align:right;white-space:nowrap;color:rgba(255,255,255,.45)}
.pp-row[data-phase=idle] .pp-age{color:rgba(255,255,255,.32)}
.pp-chev{all:unset;box-sizing:border-box;width:28px;height:28px;border-radius:50%;display:grid;place-items:center;background:rgba(255,255,255,.045);color:rgba(255,255,255,.68);cursor:default}
.pp-row[data-phase=idle] .pp-chev{background:rgba(255,255,255,.02);color:rgba(255,255,255,.42)}
.pp-chev:hover{background:rgba(255,255,255,.12)}
.pp-chev:focus-visible{outline:2px solid #fff;outline-offset:1px}
.pp-detail{display:flex;flex-direction:column;align-items:flex-start;gap:7px;padding:0 var(--in) 12px calc(var(--in) + 30px);background:rgba(255,255,255,.015)}
.pp-row[data-ind=bar] .pp-detail,.pp-row[data-ind=tint] .pp-detail{padding-left:max(28px,var(--in))}
.pp-d1{font-size:12.5px;font-weight:600;color:rgba(255,255,255,.84)}
.pp-d2{font:600 11.5px/1.3 ${MONO};color:rgba(255,255,255,.78)}
.pp-cmd{font:600 11.5px/1.3 ${MONO};color:rgba(255,255,255,.78);background:rgba(255,255,255,.045);border-radius:7px;padding:6px 10px}
.pp-dh{display:flex;align-items:center;gap:10px;align-self:stretch;min-height:22px}
.pp-note{font-size:11.2px;line-height:15px;color:rgba(255,255,255,.62)}
.pp-btns{display:flex;gap:6px;align-self:stretch}
.pp-pb{flex:1;height:26px;border-radius:13px;display:flex;align-items:center;justify-content:center;padding:0 14px;font-size:11.5px;font-weight:600;background:rgba(255,255,255,.08);color:#fff}
.pp-pb.allow{background:rgba(47,210,139,.22);box-shadow:inset 0 0 0 1px rgba(47,210,139,.55)} .pp-pb.deny{background:rgba(255,97,89,.2);box-shadow:inset 0 0 0 1px rgba(255,97,89,.5)}
.pp-btns .pp-pb:nth-child(3){flex:1.3;background:rgba(255,255,255,.1);box-shadow:inset 0 0 0 1px rgba(255,255,255,.18)} .pp-btns .pp-pb:nth-child(4){flex:1.4;font-weight:500;color:rgba(255,255,255,.62)}
.pp-qh{font:600 10.5px/1 ${MONO};letter-spacing:.02em;text-transform:uppercase;color:rgba(255,255,255,.62)} .pp-qq{font-size:12.5px;font-weight:600;margin-top:-3px}
.pp-opts{display:flex;gap:6px} .pp-opts span{padding:6px 12px;border-radius:15px;font-size:12px;font-weight:600;background:rgba(255,255,255,.12);box-shadow:inset 0 0 0 1px rgba(255,255,255,.18)}
.pp-pb.dis{align-self:stretch;flex:none;opacity:.5;background:rgba(47,210,139,.12);box-shadow:inset 0 0 0 1px rgba(47,210,139,.3);color:rgba(255,255,255,.7)}
.pp-reply{display:flex;align-items:center;gap:6px;align-self:stretch} .pp-reply .pp-pb{flex:none}
.pp-input{flex:1;height:28px;border-radius:14px;display:flex;align-items:center;padding:0 12px;font-size:12px;color:rgba(255,255,255,.55);background:rgba(255,255,255,.1);box-shadow:inset 0 0 0 1px rgba(255,255,255,.14)}
.pp-usage{margin-left:auto;display:flex;gap:6px;flex:none}
.pp-usage+.pp-gear{margin-left:0}
.pp-uchip{display:inline-flex;align-items:center;gap:6px;font:600 10px/1 ${MONO};background:rgba(255,255,255,.08);border-radius:999px;padding:4px 8px;color:rgba(255,255,255,.62);white-space:nowrap}
.pp-mute{width:22px;height:22px;margin-left:-4px;display:grid;place-items:center;flex:none;color:rgba(255,255,255,.8)} .pp-mute svg{width:14px;height:14px;fill:none;stroke:currentColor;stroke-width:2.3;stroke-linecap:round}
.pp-actw{display:none;flex:none} .pp-actw:not(:empty){display:inline-flex}
.pp-panel[data-dp="0"] .pp-dot{animation:none!important}
/* the light round the island (Glow): subtle is the plain rim; off keeps a hairline; vivid is wider and breathes */
.pp-pill[data-glow=off],.pp-ms[data-glow=off]{box-shadow:inset 1px 0 0 rgba(255,255,255,.08),inset -1px 0 0 rgba(255,255,255,.08),inset 0 -1px 0 rgba(255,255,255,.08)}
.pp-pill[data-glow=vivid],.pp-ms[data-glow=vivid]{animation:pp-gp calc(2.8s / var(--spd,1)) ease-in-out infinite}
@keyframes pp-gp{0%,100%{box-shadow:inset 1px 0 0 var(--pp-rim),inset -1px 0 0 var(--pp-rim),inset 0 -1px 0 var(--pp-rim),0 8px 20px -4px var(--pp-rim)}50%{box-shadow:inset 1px 0 0 var(--pp-rim),inset -1px 0 0 var(--pp-rim),inset 0 -1px 0 var(--pp-rim),0 10px 30px -2px var(--pp-rim)}}
/* the motion preview: the island opening and folding with the chosen animation, speed, effects and light */
.pp-stage.m{padding:14px 14px 18px;display:flex;flex-direction:column;align-items:center;gap:12px}
.pp-m{position:relative;width:100%;height:240px}
.pp-ms{position:absolute;top:0;left:50%;transform:translateX(-50%);overflow:hidden;background:var(--pp-fill,#0d0d10);border-radius:0 0 16px 16px;--pp-rim:rgba(255,255,255,.1);
  box-shadow:inset 1px 0 0 var(--pp-rim),inset -1px 0 0 var(--pp-rim),inset 0 -1px 0 var(--pp-rim),0 6px 14px -7px var(--pp-rim);
  transition:width var(--d,.7s) var(--c,ease),height var(--d,.7s) var(--c,ease),border-radius var(--d,.7s) var(--c,ease),box-shadow .4s ease}
.pp-mc,.pp-mo{position:absolute;top:0;left:50%;transition:opacity .22s ease}
.pp-mc{transform:translateX(-50%)} .pp-mo{width:560px;margin-left:-280px}
.pp-ms:not(.open) .pp-mo,.pp-ms.open .pp-mc{opacity:0;pointer-events:none}
.pp-ms.pop{animation:pp-pop calc(.3s / var(--spd,1)) ease both} @keyframes pp-pop{from{opacity:0}to{opacity:1}}
.pp-mo .pp-panel{box-shadow:none;border-radius:0}
/* the pictures on the cards of Animations & graphics (they move as the real thing does) */
.pp-ico .fx-act{transform:scale(2)}
.pp-oa{position:relative;width:96px;height:44px}
.pp-oa i{position:absolute;top:0;left:50%;margin-left:-32px;width:64px;height:38px;border-radius:0 0 9px 9px;background:rgba(244,242,234,.88);transform-origin:50% 0;animation:pp-oa var(--t,2.3s) infinite}
@keyframes pp-oa{0%{transform:scale(.42,.3);animation-timing-function:var(--oc,ease)}30%{transform:scale(1);animation-timing-function:step-end}60%{transform:scale(1);animation-timing-function:var(--oc,ease)}90%,100%{transform:scale(.42,.3)}}
.pp-oa.fade i{animation-name:pp-of} @keyframes pp-of{0%,100%{opacity:0;transform:none}15%,70%{opacity:1;transform:none}}
.pp-oa.instant i{animation-name:pp-oi} @keyframes pp-oi{0%,49.9%{transform:scale(.42,.3)}50%,100%{transform:scale(1)}}
/* a card taking the place of the list (and back): the same two layers as the island's own transition (the ct-* rules of mac_widget.html) */
.pp-ct{position:relative;display:block;width:96px;height:44px;overflow:hidden}
.pp-ct i{position:absolute;left:12px;right:12px;top:6px;bottom:6px;border-radius:7px;animation:2.4s infinite ease-in-out}
.pp-ct i.a{background:rgba(244,242,234,.82);animation-name:pp-ca} .pp-ct i.b{background:rgba(255,176,46,.88);animation-name:pp-cb}
.pp-ct.blur{--bl:5px;--ta:scale(1.05);--tb:scale(.95)} .pp-ct.slide{--ta:translateX(-28px);--tb:translateX(28px)} .pp-ct.none i{animation-timing-function:step-end}
@keyframes pp-ca{0%,38%{opacity:1;filter:none;transform:none}50%,100%{opacity:0;filter:blur(var(--bl,0px));transform:var(--ta,none)}}
@keyframes pp-cb{0%,38%{opacity:0;filter:blur(var(--bl,0px));transform:var(--tb,none)}50%,88%{opacity:1;filter:none;transform:none}100%{opacity:0;filter:blur(var(--bl,0px));transform:var(--tb,none)}}
.fx-still .pp-ct i{animation:none} .fx-still .pp-ct i.b{display:none}
.pp-mini{position:relative;display:flex;align-items:center;gap:8px;width:104px;height:28px;padding:0 10px;border-radius:8px;background:rgba(255,255,255,.05);overflow:hidden}
.pp-md{flex:none;width:8px;height:8px;border-radius:50%;background:var(--dc,#2fd28b);box-shadow:0 0 5px color-mix(in srgb,var(--dc,#2fd28b) 50%,transparent)}
.pp-mini.pulse .pp-md{animation:pp-pulse 1.4s ease-in-out infinite}
.pp-ico .fx-ov .fl{animation-iteration-count:infinite;animation-duration:2.4s}
.pp-stg{display:flex;flex-direction:column;gap:4px} .pp-stg i{display:block;width:80px;height:8px;border-radius:4px;background:rgba(244,242,234,.5);animation:pp-sg 2.4s infinite;animation-delay:calc(var(--i) * .16s)}
@keyframes pp-sg{0%{opacity:0;transform:translateY(-8px)}18%,80%{opacity:1;transform:none}100%{opacity:0;transform:none}}
.pp-tk{display:inline-block;font:600 15px/1 ${MONO};color:rgba(244,242,234,.9);animation:pp-tkl 2s infinite}
@keyframes pp-tkl{0%,45%{opacity:1;transform:none}50%{opacity:0;transform:translateY(6px)}51%{opacity:0;transform:translateY(-6px)}58%,100%{opacity:1;transform:none}}
.pp-gi{width:76px;height:22px;border-radius:0 0 11px 11px;background:#0d0d10;--pp-rim:rgba(255,176,46,.7);box-shadow:inset 0 0 0 1px rgba(255,255,255,.1)}
.pp-gi[data-glow=subtle]{box-shadow:inset 1px 0 0 var(--pp-rim),inset -1px 0 0 var(--pp-rim),inset 0 -1px 0 var(--pp-rim),0 6px 14px -7px var(--pp-rim)}
.pp-gi[data-glow=vivid]{animation:pp-gp 2.8s ease-in-out infinite}
.pp-speed{display:flex;align-items:center;gap:14px;padding:12px 14px;border-radius:14px;border:1px solid var(--sep);background:var(--card)}
.pp-speed input{flex:1;min-width:0;accent-color:var(--accent)} .pp-speed b{font:600 13px/1 ${MONO};min-width:44px;text-align:right}
.pp-tg{display:flex;flex-direction:column;gap:10px;padding:12px;border-radius:14px;border:1px solid var(--sep);background:var(--card);text-align:center;min-width:0}
.pp-tg:hover{background:var(--hover)} .pp-tg[aria-checked="true"]{outline:2px solid var(--ink);outline-offset:-1px}
.pp-tg .pp-ico{height:56px;border-radius:10px;background:#16161c;display:grid;place-items:center;overflow:hidden;color:#f4f2ea}
.pp-tg .pp-t{font-size:12.5px;font-weight:500} .pp-tg .pp-s{font-size:11px;color:var(--label2)}
html.fx-still .pp-ico *,html.fx-still .pp-ms *{animation:none!important}
@media (max-width:640px){.pp-term{display:none}.pp-eyebrow{display:none}}
`;
  (function () { const s = document.createElement("style"); s.textContent = CSS; document.head.append(s); })();

  /* ---------- small DOM helpers (textContent only) ---------- */
  const NS = "http://www.w3.org/2000/svg";
  function el(tag, cls, ...kids) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    for (const k of kids.flat()) if (k != null) e.append(k);
    return e;
  }
  function icon16(paths) {
    const s = document.createElementNS(NS, "svg");
    s.setAttribute("viewBox", "0 0 16 16"); s.setAttribute("aria-hidden", "true");
    for (const d of paths) { const p = document.createElementNS(NS, "path"); p.setAttribute("d", d); s.append(p); }
    return s;
  }
  const P = {
    gear: ["M8 5.7a2.3 2.3 0 1 0 0 4.6 2.3 2.3 0 0 0 0-4.6z", "M8 1.8v1.6M8 12.6v1.6M1.8 8h1.6M12.6 8h1.6M3.6 3.6l1.1 1.1M11.3 11.3l1.1 1.1M3.6 12.4l1.1-1.1M11.3 4.7l1.1-1.1"],
    down: ["M3.5 6l4.5 4.5L12.5 6"],
    right: ["M6 3.5L10.5 8 6 12.5"],
    check: ["M3.5 8.5l3 3 6-6.5"],
    done: ["M8 2.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 0 0 0-11z", "M5.6 8.2l1.7 1.7 3.1-3.5"],
  };
  const noTr = (e) => { e.setAttribute("translate", "no"); return e; };
  const mono = (text, style) => { const s = el("span"); s.textContent = text; s.style.cssText = "font:600 12px/1 " + MONO + ";" + (style || ""); return s; };

  /* ---------- the companion (mascot.js), or the logo when the companion is switched off ---------- */
  function glyph() {
    const host = el("div", "pp-glyph");
    const mc = el("div"); host.append(mc);
    const m = Mascot.mount(mc);
    let logo = null;
    return {
      el: host,
      show(state, cfg, makeLogo) {
        const on = !cfg || cfg.on !== false;
        mc.style.display = on ? "" : "none";
        if (!on && !logo) { logo = makeLogo(); host.append(logo); }
        if (logo) logo.style.display = on ? "none" : "";
        m.configure({ on, intensity: (cfg && cfg.intensity) || "subtle", idle: true, pointer: false, reduce: !!(cfg && cfg.reduce) });
        m.set(state);
      },
    };
  }
  const MASCOT_STATE = { idle: "idle", running: "working", waiting: "waiting" };

  /* ---------- the closed island ---------- */
  /* `V6RightSlotView.balancedRows` / `cellGeometry`: the agents grid for 3 sessions is one row of 8 pt tiles */
  const rightWidth = (slot) => (slot === "count" ? 14.4 : slot === "agents" ? 3 * 8 + 2 * 2 : 0);
  const labelWidth = (text) => text.length * 7.3 + 10;   // `V6CenterLabelView.intrinsicWidth`

  function closedPill() {
    const g = glyph();
    const label = el("span", "pp-label");
    const right = el("span", "pp-right");
    const act = el("span", "pp-actw");
    const pill = el("div", "pp-pill", g.el, label, el("span", "pp-spacer"), act, right);
    const wrap = el("div", "pp-closed", el("div", "pp-hw"), pill);
    let key = "", graphic = null;
    return {
      el: wrap,
      /* layout: "external" | "macbook"; mode: "idle" | "running" | "waiting"; centerLabel / rightSlot / background: the island_prefs.rs values;
         activity: the graphic chosen for `mode` ("none" or one of island_fx.js); glow; speed: a factor; reduce: no motion */
      update(o) {
        wrap.dataset.layout = o.layout;
        pill.style.setProperty("--pp-fill", FILL[o.background] || FILL.graphite);
        pill.style.setProperty("--pp-rim", RIM[o.mode]);
        pill.dataset.glow = o.glow || "subtle";
        IslandFx.SPEED(pill, o.speed); pill.classList.toggle("fx-still", !!o.reduce);
        g.show(MASCOT_STATE[o.mode], o.mascot, o.logo);
        // the activity graphic of this state, before the right slot
        const kind = o.activity && o.activity !== "none" ? o.activity : "";
        if (act.dataset.k !== kind) { act.dataset.k = kind; act.replaceChildren(); graphic = kind ? IslandFx.activity(kind) : null; if (graphic) act.append(graphic); }
        if (graphic) graphic.dataset.mode = o.mode;
        act.style.marginRight = kind && o.rightSlot !== "none" ? "6px" : "0";
        // the centre label: external displays only (a camera notch covers that space), and only while there is something to say
        let text = "";
        if (o.layout === "external" && o.centerLabel !== "off") {
          if (o.mode === "waiting") text = "Permission needed";
          else if (o.mode === "running") text = o.centerLabel === "agentAction" ? "Claude \u00b7 editing" : "open-island";
        }
        if (label.textContent !== text) label.textContent = text;
        const k = o.rightSlot + "|" + o.mode;
        if (k !== key) {
          key = k; right.replaceChildren();
          if (o.rightSlot === "count") right.append(el("span", "pp-count", "\u00d73"));
          else if (o.rightSlot === "agents") right.append(tiles(o.mode === "waiting" ? 1 : -1));
        }
        const room = kind ? 6 + 18 : 0;   // island_geometry.rs: the graphic's width and its gap; a camera notch's wings both grow by it
        const w = o.layout === "macbook" ? 44 + NOTCH_W + 44 + 2 * room
          : Math.max(70, PILL_H + 24 + (text ? 6 + labelWidth(text) : 0) + room + (o.rightSlot === "none" ? 0 : 6 + rightWidth(o.rightSlot)));
        pill.style.width = Math.round(w) + "px";
      },
    };
  }
  /* three Claude sessions, one of them waiting in the waiting state (it breathes) */
  function tiles(waiting) {
    const row = el("div");
    for (let i = 0; i < 3; i++) {
      const t = el("i", i === waiting ? "w" : ""); t.style.background = CLAUDE; row.append(t);
    }
    return el("span", "pp-tiles", row);
  }

  /* ---------- the opened island: the session list ---------- */
  const T0 = MAC ? "Ghostty" : "Windows Terminal";
  /* Open Island's `previewSessionItems` (rank: lower is first) */
  const ITEMS = [
    { id: "approval", project: "open-island", branch: "v8-design", detail: "Approve shell command", agent: "Codex", short: "codex", color: CODEX, prompt: "You: implement the plan", term: T0, age: "now", phase: "approval", attn: 0, upd: 2 },
    { id: "answer", project: "open-island", branch: "main", detail: "Waiting for answer", agent: "Claude", short: "claude", color: CLAUDE, prompt: "You: choose notification copy", term: T0, age: "1m", phase: "answer", attn: 1, upd: 3 },
    { id: "running", project: "website", branch: "main", detail: "Editing session list preview", agent: "Cursor", short: "cursor", color: "#7a5cff", prompt: "You: tighten the settings UI", term: "Cursor", age: "2m", phase: "running", attn: 2, upd: 0 },
    { id: "done", project: "docs", branch: "main", detail: "Reply available", agent: "Gemini", short: "gemini", color: "#42e86b", prompt: "You: summarize the design bundle", term: "WezTerm", age: null, phase: "done", attn: 3, upd: 1 },
    { id: "idle", project: "open-island", branch: null, detail: "Completed earlier", agent: "Codex", short: "codex", color: CODEX, prompt: null, term: T0, age: "idle", phase: "idle", attn: 4, upd: 4 },
  ];
  const STALE_TEXT = { twoMinutes: "2 min", fiveMinutes: "5 min", tenMinutes: "10 min", twentyMinutes: "20 min", never: "Never" };
  const SECTIONS = [["approval", "Needs approval"], ["answer", "Needs answer"], ["running", "In progress"], ["done", "Just done"], ["idle", "Idle"]];

  const PHASE = { approval: "approval", answer: "question", running: "running", done: "completed", idle: "inactive" };
  function sessionList() {
    const mc = glyph();
    mc.show("waiting", { on: true, intensity: "subtle" });
    const metric = (n, text, tint) => el("span", "", tint ? Object.assign(el("i"), { style: "background:" + tint }) : null, text == null ? String(n) : n + " " + text);
    const usage = el("div", "pp-usage", ...[["Cl", [["5h", 3, "#2fd28b"], ["7d", 50, "#2fd28b"]]], ["Cx", [["7d", 77, "#ffb02e"]]]].map(([n, ws]) => el("span", "pp-uchip", el("b", "", n), ...ws.map(([l, p, c]) => Object.assign(el("span", "", l + " " + p + "%"), { style: "color:" + c })))));
    const metrics = el("div", "pp-metrics", Object.assign(metric(5, null), { className: "tot" }), metric(2, "wait", TINT.approval), metric(1, "run", TINT.running), metric(1, "done", TINT.done), metric(1, "idle", TINT.idle));
    const gear = el("span", "pp-gear", icon16(P.gear));
    const mute = el("span", "pp-mute", icon16(["M5.4 3.4v9.2M10.6 3.4v9.2"]));   // the sound button: Open Island's `||`
    const head = el("div", "pp-head", mc.el, mute, el("span", "pp-eyebrow", "Sessions"), metrics, usage, gear);
    const body = el("div");
    const clip = el("div", "pp-clip", head, body, el("div", "pp-foot"));
    const panel = el("div", "pp-panel", clip);
    const opened = new Set(ITEMS.filter(i => i.phase !== "idle").map(i => i.id));   // like the island: every live row starts open
    let last = null, rowEls = {};

    function indicator(it, ind) {
      if (ind === "bar" || ind === "tint") return null;
      if (ind === "animatedDot") return el("span", "pp-ind", el("span", "pp-dot"));
      const g = it.phase === "idle" ? Object.assign(el("span", "pp-dot"), { style: "width:4px;height:4px;box-shadow:none;opacity:.6" })
        : it.phase === "done" ? icon16(P.done)
        : it.phase === "running" ? el("span", "pp-gl", el("i"), el("i"), el("i"))
        : el("span", "pp-gl", Object.assign(el("i"), { style: "height:10px" }), Object.assign(el("i"), { style: "height:10px" }));
      return el("span", "pp-ind", g);
    }
    /* the body of an open row, as the island draws it: what the session needs: the command with Allow / Deny / Always allow, the question
       with its options, the reply box. (Clicking the row jumps to the session.) */
    function detail(it) {
      const d = el("div", "pp-detail");
      const dh = el("div", "pp-dh");
      const btns = (...names) => el("div", "pp-btns", ...names.map((n, i) => el("span", "pp-pb" + (i === 0 ? " allow" : i === 1 ? " deny" : ""), n)));
      if (it.phase === "approval") d.append(dh, noTr(el("div", "pp-cmd", "$ npm run build")), noTr(btns("Allow", "Deny", "Always allow Bash", "Ask in terminal"))), dh.append(el("div", "pp-d1", "Tool permission requested"));
      else if (it.phase === "answer") d.append(dh, el("div", "pp-qh", "Copy"), el("div", "pp-qq", "Which notification copy?"), noTr(el("div", "pp-opts", el("span", "", "Short"), el("span", "", "Friendly"))), el("span", "pp-pb dis", "Submit")), dh.append(el("div", "pp-d1", "Pick or type an answer"));
      else if (it.phase === "running") d.append(dh), dh.append(el("div", "pp-d2", it.detail));
      else if (it.phase === "done") d.append(dh, el("div", "pp-reply", el("span", "pp-input", "Reply to Gemini\u2026"), el("span", "pp-pb", "Send"))), dh.append(el("div", "pp-d1", "Reply available"));
      else d.append(dh, el("div", "pp-note", "You: wrap up the release notes"));
      return d;
    }
    function row(it, o) {
      const open = !o.compact && opened.has(it.id);
      const title = el("div", "pp-title");
      title.append(noTr(el("b", "", it.project)));
      if (it.branch) title.append(noTr(el("u", "", " (" + it.branch + ")")));
      title.append(el("s", "", " \u00b7 "), it.detail);
      const agent = noTr(el("span", "pp-agent", it.short)); agent.style.setProperty("--ac", it.color);
      const term = noTr(el("span", "pp-term", it.term));
      const chev = el("button", "pp-chev", icon16(open ? P.down : P.right));
      chev.type = "button"; chev.setAttribute("aria-label", open ? "Collapse" : "Expand"); chev.setAttribute("aria-expanded", String(open));
      /* one open at a time: opening a row closes the others, closing one closes only it */
      chev.addEventListener("click", () => { if (opened.has(it.id)) opened.delete(it.id); else { opened.clear(); opened.add(it.id); } draw(last); });
      const age = it.phase === "done" ? STALE_TEXT[o.threshold] : it.age;
      const r1 = el("div", "pp-r1", indicator(it, o.indicator),
        el("div", "pp-tx", title, it.prompt ? el("div", "pp-prompt", it.prompt) : null),
        el("div", "pp-side", agent, term, el("span", "pp-age", age), chev));
      const r = el("div", "pp-row", o.indicator === "bar" ? el("span", "pp-bar") : null, r1, open ? detail(it) : null);
      r.dataset.phase = it.phase; r.dataset.ind = o.indicator; r.style.setProperty("--tc", TINT[it.phase]);
      rowEls[it.phase] = r;
      if (!o.reduce) IslandFx.decorateRow(r, PHASE[it.phase], o.fx || {}, false);
      return r;
    }
    function sorted(o) {
      const by = o.sort === "attention" ? (a, b) => a.attn - b.attn || a.upd - b.upd : (a, b) => a.upd - b.upd;
      return ITEMS.slice().sort(by);
    }
    function groups(o, items) {
      if (o.group === "state") return SECTIONS.map(([ph, title]) => ({ title, tint: TINT[ph], items: items.filter(i => i.phase === ph) })).filter(s => s.items.length);
      if (o.group === "agent") return ["Codex", "Claude", "Cursor", "Gemini"].map(a => ({ title: a, brand: true, tint: (items.find(i => i.agent === a) || {}).color, items: items.filter(i => i.agent === a) })).filter(s => s.items.length);
      if (o.group === "project") return ["open-island", "website", "docs"].map(p => ({ title: p, brand: true, tint: TINT[(items.find(i => i.project === p) || {}).phase], items: items.filter(i => i.project === p) })).filter(s => s.items.length);
      return [{ title: null, items }];
    }
    function draw(o) {
      panel.dataset.profile = o.profile;
      panel.dataset.dp = o.fx && o.fx.dotPulse === false ? "0" : "1";
      panel.style.setProperty("--pp-fill", FILL[o.background] || FILL.graphite);
      IslandFx.SPEED(panel, o.speed); panel.classList.toggle("fx-still", !!o.reduce);
      rowEls = {};
      const kids = [];
      for (const s of groups(o, sorted(o))) {
        if (s.title) {
          const dot = el("i"); dot.style.background = s.tint || "rgba(255,255,255,.35)";
          const t = el("span", "", s.title); if (s.brand) noTr(t);
          kids.push(el("div", "pp-sh", dot, t, el("b", "", String(s.items.length))));
        }
        for (const it of s.items) kids.push(row(it, o));
      }
      body.replaceChildren(...kids);
    }
    /* what happens again and again on the real island, once more: the rows come in, a session finishes, an age ticks over */
    function replay() {
      if (!last || last.reduce || document.hidden || !panel.isConnected || panel.offsetParent === null) return;
      const fx = last.fx || {};
      if (fx.flash && rowEls.done) { IslandFx.decorateRow(rowEls.done, "completed", fx, false); IslandFx.decorateRow(rowEls.done, "completed", fx, true); }
      if (fx.stagger) IslandFx.enter(Array.from(body.querySelectorAll(".pp-row")), 0);
      if (fx.tick) { const ages = body.querySelectorAll(".pp-age"); if (ages.length) IslandFx.tick(ages[0]); metrics.querySelectorAll("span").forEach(s => IslandFx.tick(s)); }
    }
    return {
      el: panel, replay,
      /* profile: "notch" | "pill"; background / indicator / group / sort / threshold: the island_prefs.rs values; fx: { dotPulse, shimmer, needsGlow,
         flash, stagger, tick }; speed: a factor; reduce: no motion */
      update(o) { last = o; draw(o); },
    };
  }

  /* ---------- the island opening and folding (Animations & graphics) ---------- */
  const SPRING = "linear(0,.0764,.2312,.4002,.5535,.6797,.7774,.8497,.9014,.9371,.9611,.9769,.9868,.993,.9966,.9986,.9997,1.0002,1.0004,1.0005,1.0004,1.0003,1)";
  /* the closed island and the opened one in a shell that grows from one to the other with the chosen animation and speed, again and again
     (`auto`), with the glow, the graphic and the row effects of the profile being edited */
  function motionPreview() {
    const pill = closedPill(), list = sessionList();
    const shell = el("div", "pp-ms", el("div", "pp-mc", pill.el), el("div", "pp-mo", list.el));
    const box = el("div", "pp-m", shell);
    let o = null, openNow = false, phase = 0, listSig = "";
    function size() {
      const closedW = pill.el.querySelector(".pp-pill").offsetWidth || 200, openH = list.el.offsetHeight || 200;
      box.style.height = Math.max(120, openH + 16) + "px";
      shell.style.width = (openNow ? 560 : closedW) + "px"; shell.style.height = (openNow ? openH : PILL_H) + "px";
      shell.style.borderRadius = openNow ? "0 0 22px 22px" : "0 0 " + PILL_H / 2 + "px " + PILL_H / 2 + "px";
    }
    function go(on) {
      if (on === openNow && shell.style.height) return;
      openNow = on; shell.classList.toggle("open", on);
      if (o && o.openAnimation === "fade" && !o.reduce) { shell.classList.remove("pop"); void shell.offsetWidth; shell.classList.add("pop"); }
      size();
      if (on && o && !o.reduce) list.replay();
    }
    function step() {
      if (!o || o.reduce || document.hidden || shell.offsetParent === null) return;
      phase = (phase + 1) % 6;
      if (phase === 1) go(true); else if (phase === 5) go(false);
    }
    setInterval(step, 800);
    return {
      el: box,
      /* the island's prefs of the profile being edited (`island_prefs.rs` field names) plus `profile`, `mode`, `mascot`, `logo`, `reduce` */
      update(p) {
        const first = !o; o = p;
        const fx = { dotPulse: p.dotPulse, shimmer: p.rowShimmer, needsGlow: p.needsGlow, flash: p.completionFlash, stagger: p.rowStagger, tick: p.tickNumbers };
        const speed = (p.animationSpeed || 100) / 100;
        pill.update({ layout: p.profile === "notch" ? "macbook" : "external", mode: p.mode, centerLabel: p.centerLabel, rightSlot: p.rightSlot, background: p.background, mascot: p.mascot, logo: p.logo,
          activity: p[p.mode === "running" ? "activityRunning" : p.mode === "waiting" ? "activityWaiting" : "activityIdle"], glow: p.glow, speed, reduce: p.reduce });
        const sig = JSON.stringify([p.profile, p.background, p.stateIndicator, p.sessionGroup, p.sessionSort, p.completedStaleThreshold, fx, speed, p.reduce]);
        if (sig !== listSig) { listSig = sig; list.update({ profile: p.profile, background: p.background, indicator: p.stateIndicator, group: p.sessionGroup, sort: p.sessionSort, threshold: p.completedStaleThreshold, fx, speed, reduce: p.reduce, compact: true }); }
        shell.style.setProperty("--pp-fill", FILL[p.background] || FILL.graphite); shell.style.setProperty("--pp-rim", RIM[p.mode]); shell.dataset.glow = p.glow || "subtle";
        IslandFx.SPEED(shell, speed);
        const m = IslandFx.motion(p.reduce ? "instant" : p.openAnimation, speed, { dur: 0.7, curve: SPRING });
        shell.style.setProperty("--d", m.dur + "s"); shell.style.setProperty("--c", m.curve);
        if (p.reduce) { openNow = true; shell.classList.add("open"); }
        size();
        if (first) go(false);
      },
      /* open it now, as the island does when a request comes in */
      replay() { phase = 0; go(false); setTimeout(() => go(true), 350); },
    };
  }

  /* ---------- the picture on each choice card ---------- */
  const tile = (color, w, h, r, extra) => { const t = el("span"); t.style.cssText = "display:block;flex:none;width:" + w + "px;height:" + h + "px;border-radius:" + r + "px;background:" + color + ";" + (extra || ""); return t; };
  const line = (w, a) => tile("rgba(244,242,234," + a + ")", w, 5, 2);
  const col = (gap, align, ...kids) => { const c = el("span"); c.style.cssText = "display:flex;flex-direction:column;gap:" + gap + "px;align-items:" + align; c.append(...kids); return c; };
  const rowOf = (gap, ...kids) => { const c = el("span"); c.style.cssText = "display:flex;align-items:center;gap:" + gap + "px"; c.append(...kids); return c; };
  const chip = (a, b, c, color) => {
    const x = el("span"); x.style.cssText = "display:inline-flex;align-items:center;gap:4px;padding:3px 6px;border-radius:999px;background:rgba(255,255,255,.07);font:600 9.5px/1 " + MONO;
    const n = (t, s) => { const q = el("span", "", t); q.style.cssText = s; return q; };
    x.append(n(a, "color:rgba(244,242,234,.66)"), n(b, "color:rgba(244,242,234,.42);font-size:9px"), n(c, "color:" + color + ";font-weight:700"));
    return x;
  };

  const ICONS = {
    rightSlot: {
      count: () => mono("\u00d73", "color:rgba(244,242,234,.72)"),
      agents: () => rowOf(2, tile(CLAUDE, 8, 8, 1.5), tile(CLAUDE, 8, 8, 1.5), tile(CLAUDE, 8, 8, 1.5)),
      none: () => mono("\u2014", "color:rgba(244,242,234,.5);font-size:14px"),
    },
    centerLabel: {
      agentAction: () => mono("Claude \u00b7 editing", "font-weight:500;font-size:11.5px;color:rgba(244,242,234,.9)"),
      sessionName: () => mono("open-island", "font-weight:500;font-size:11.5px;color:rgba(244,242,234,.9)"),
      off: () => mono("\u2014", "font-weight:500;font-size:11.5px;color:rgba(244,242,234,.4)"),
    },
    background: {
      graphite: () => pillShape(FILL.graphite),
      black: () => pillShape(FILL.black),
    },
    usageDisplay: {
      compact: () => { const r = rowOf(6, chip("Cl", "5h", "42%", CLAUDE), chip("Cx", "7d", "13%", CODEX)); r.style.width = "104px"; r.style.justifyContent = "center"; return r; },
      hidden: () => line(72, 0.18),
    },
    stateIndicator: {
      animatedDot: () => stateRow(() => { const d = tile(CODEX, 10, 10, 5, "box-shadow:0 0 5px " + CODEX + "8c"); return d; }, 0.22, false),
      bar: () => stateRow(() => tile(CODEX, 4, 28, 2), 0.22, false),
      glyph: () => stateRow(() => { const s = icon16(["M8 1l1.7 5.3L15 8l-5.3 1.7L8 15l-1.7-5.3L1 8l5.3-1.7z"]); s.style.cssText = "width:16px;height:16px;fill:" + CODEX + ";stroke:none"; return s; }, 0.22, false),
      tint: () => stateRow(() => tile("rgba(244,242,234,.72)", 10, 10, 5), 0.55, true),
    },
    sessionGroup: {
      none: () => col(4, "flex-start", line(72, 0.42), line(54, 0.28), line(64, 0.22)),
      state: () => col(4, "flex-start", groupBlock(52), groupBlock(70)),
      agent: () => col(4, "flex-start", agentBlock(CLAUDE), agentBlock(CODEX)),
      project: () => col(4, "flex-start", groupBlock(76), groupBlock(46)),
    },
    sessionSort: {
      attention: () => sortRows([["!", 62, CLAUDE], ["2", 48, "rgba(244,242,234,.28)"], ["3", 58, "rgba(244,242,234,.2)"]]),
      lastUpdate: () => sortRows([["1", 64, "rgba(244,242,234,.38)"], ["2", 56, "rgba(244,242,234,.3)"], ["3", 42, "rgba(244,242,234,.22)"]]),
    },
    activityIdle: Object.fromEntries([...IslandFx.KINDS, "none"].map(k => [k, () => actIcon(k, "idle")])),
    activityRunning: Object.fromEntries([...IslandFx.KINDS, "none"].map(k => [k, () => actIcon(k, "running")])),
    activityWaiting: Object.fromEntries([...IslandFx.KINDS, "none"].map(k => [k, () => actIcon(k, "waiting")])),
    openAnimation: Object.fromEntries(["spring", "smooth", "bouncy", "fade", "instant"].map(k => [k, () => openIcon(k)])),
    cardTransition: Object.fromEntries(["blur", "slide", "fade", "none"].map(k => [k, () => { const box = el("span", "pp-ct " + k); box.append(el("i", "a"), el("i", "b")); return box; }])),
    glow: {
      off: () => glowIcon("off"),
      subtle: () => glowIcon("subtle"),
      vivid: () => glowIcon("vivid"),
    },
    dotPulse: { _: () => { const m = el("span", "pp-mini pulse", el("span", "pp-md"), line(42, 0.4)); return m; } },
    rowShimmer: { _: () => { const m = el("span", "pp-mini", el("span", "pp-md"), line(42, 0.4)); IslandFx.decorateRow(m, "running", { shimmer: true }, false); return m; } },
    needsGlow: { _: () => { const m = el("span", "pp-mini", el("span", "pp-md"), line(42, 0.4)); m.firstChild.style.setProperty("--dc", "#ffb02e"); IslandFx.decorateRow(m, "approval", { needsGlow: true }, false); return m; } },
    completionFlash: { _: () => { const m = el("span", "pp-mini", el("span", "pp-md"), line(42, 0.4)); m.firstChild.style.setProperty("--dc", "#8dffb8"); IslandFx.decorateRow(m, "completed", {}, true); return m; } },
    rowStagger: { _: () => { const s = el("span", "pp-stg"); for (let i = 0; i < 3; i++) { const b = el("i"); b.style.setProperty("--i", i); s.append(b); } return s; } },
    tickNumbers: { _: () => el("span", "pp-tk", "12m") },
  };
  /* the graphic of a choice card, in the state it is chosen for */
  function actIcon(kind, mode) {
    if (kind === "none") return mono("\u2014", "color:rgba(244,242,234,.5);font-size:14px");
    const a = IslandFx.activity(kind); a.dataset.mode = mode; return a;
  }
  /* the island growing and folding, with the animation's own curve */
  function openIcon(kind) {
    const m = IslandFx.motion(kind, 1, { dur: 0.7, curve: SPRING }), box = el("span", "pp-oa" + (kind === "fade" || kind === "instant" ? " " + kind : "")), i = el("i");
    box.style.setProperty("--oc", m.curve); box.style.setProperty("--t", Math.max(0.9, m.dur / 0.3) + "s");
    box.append(i); return box;
  }
  function glowIcon(v) { const g = el("span", "pp-gi"); g.dataset.glow = v; return g; }
  function pillShape(fill) {
    const s = tile(fill, 72, 22, 0, "border-radius:0 0 11px 11px;box-shadow:inset 0 0 0 1px rgba(255,255,255,.12)");
    return s;
  }
  function stateRow(ind, lineAlpha, tinted) {
    const l = line(58, lineAlpha); l.style.height = "6px";
    const r = rowOf(8, ind(), l);
    r.style.padding = "8px 10px"; r.style.borderRadius = "8px";
    if (tinted) r.style.background = CODEX + "38";
    return r;
  }
  function groupBlock(w) { return col(3, "flex-start", line(w * 0.48, 0.48), line(w, 0.22)); }
  function agentBlock(c) { return rowOf(5, tile(c, 7, 7, 4), line(54, 0.25)); }
  function sortRows(rows) {
    const c = col(5, "flex-start");
    for (const [rank, w, color] of rows) c.append(rowOf(6, mono(rank, "font-size:9px;color:rgba(244,242,234,.55);width:12px;display:block"), tile(color, w, 5, 2)));
    c.style.width = "82px";
    return c;
  }
  function staleIcon(value) { return mono(STALE_TEXT[value], "font-size:13px;color:rgba(244,242,234,.9)"); }

  /* the picture of `value` for the choice `key` (a field of the island_prefs.rs `Appearance`); a switch has one picture, `_` */
  function iconFor(key, value) {
    if (key === "completedStaleThreshold") return staleIcon(value);
    return ICONS[key][value === undefined ? "_" : value]();
  }

  return { APPEARANCE_DEFAULTS, closedPill, sessionList, motionPreview, icon: iconFor, icon16, checkPath: P.check, STALE_TEXT, ACTIVITIES: IslandFx.KINDS };
})();
