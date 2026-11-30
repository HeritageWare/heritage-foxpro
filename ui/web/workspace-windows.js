(() => {
  "use strict";

  const storageKey = "heritageFoxPro.workspaceLayout";
  const bridge = window.webkit?.messageHandlers?.workspaceLayout;
  const inset = 4;
  const menubar = document.getElementById("workspace-menus");
  const screen = document.getElementById("screen");
  const desktopRow = document.querySelector(".desktop-row");
  const footer = document.querySelector(".window-status");
  const topDock = document.getElementById("toolbar-dock-top");
  const bottomDock = document.getElementById("toolbar-dock-bottom");
  const leftDock = document.getElementById("toolbar-dock-left");
  const rightDock = document.getElementById("toolbar-dock-right");
  const toolbarDocks = [topDock, bottomDock, leftDock, rightDock];
  const toolbars = Array.from(document.querySelectorAll(".workspace-toolbar"));
  const windows = Array.from(document.querySelectorAll(".mdi-window"));
  const settings = document.getElementById("toolbar-settings");
  const choices = Array.from(settings.querySelectorAll("[data-toolbar-id]"));
  const largeButtons = document.getElementById("large-buttons");
  const showTips = document.getElementById("show-tooltips");
  const designer = document.getElementById("form-designer");
  const geometry = {};
  const applied = new WeakMap();
  const restoreBounds = new WeakMap();
  let propertiesHidden = false;
  let zTop = 1;
  let active = null;
  let saveTimer = 0;

  // Icons: inject the shared sprite so every <use href="#icon-…"> resolves in this document.
  async function loadIcons() {
    try {
      const response = await fetch("/icons.svg", { redirect: "error" });
      if (!response.ok) return;
      const parsed = new DOMParser().parseFromString(await response.text(), "image/svg+xml");
      const sprite = parsed.documentElement;
      if (sprite?.localName !== "svg" || parsed.querySelector("parsererror, script, foreignObject")) return;
      sprite.setAttribute("aria-hidden", "true");
      sprite.setAttribute("focusable", "false");
      sprite.id = "vfp-icon-sprite";
      sprite.removeAttribute("style");
      sprite.setAttribute("width", "0");
      sprite.setAttribute("height", "0");
      document.body.prepend(document.importNode(sprite, true));
      for (const use of document.querySelectorAll("svg.vfp-icon use")) use.setAttribute("href", use.getAttribute("href"));
    } catch {
      // Toolbar buttons keep their accessible names and tooltips without the sprite.
    }
  }

  // Toolbars -----------------------------------------------------------------
  function moveToolbar(panel, x, y) {
    if (!panel.getClientRects().length) {
      panel.style.left = `${x}px`;
      panel.style.top = `${y}px`;
      return;
    }
    const minTop = Math.max(0, menubar.getBoundingClientRect().bottom);
    const maxLeft = Math.max(inset, innerWidth - panel.offsetWidth - inset);
    const maxTop = Math.max(minTop, innerHeight - panel.offsetHeight - inset);
    panel.style.left = `${Math.round(Math.min(maxLeft, Math.max(inset, x)))}px`;
    panel.style.top = `${Math.round(Math.min(maxTop, Math.max(minTop, y)))}px`;
  }

  function layoutToolbars() {
    for (const panel of toolbars) {
      if (!panel.classList.contains("is-floating") || !panel.getClientRects().length) continue;
      const { left, top } = panel.getBoundingClientRect();
      moveToolbar(panel, left, top);
    }
  }

  function sync() {
    for (const choice of choices) {
      const toolbar = document.getElementById(choice.dataset.toolbarId);
      toolbar.hidden = !choice.checked || (choice.hasAttribute("data-designer-toolbar") && !designer.open);
    }
    layoutToolbars();
    for (const win of windows) if (win.open) clampWindow(win);
    window.refreshWorkspaceMenus?.();
  }

  function dock(panel, zone) {
    if (zone && panel.parentElement !== zone) {
      const next = Array.from(zone.children).find((child) => toolbars.indexOf(child) > toolbars.indexOf(panel));
      zone.insertBefore(panel, next ?? null);
    }
    panel.dataset.lastDock = panel.parentElement.id;
    panel.classList.remove("is-floating");
    panel.style.removeProperty("left");
    panel.style.removeProperty("top");
    layoutToolbars();
  }

  function float(panel, x, y) {
    panel.classList.add("is-floating");
    moveToolbar(panel, x, y);
  }

  function dropZone(pointer) {
    const menuBottom = menubar.getBoundingClientRect().bottom;
    const topBottom = topDock.getBoundingClientRect().bottom;
    if (pointer.clientY >= menuBottom - 2 && pointer.clientY <= Math.max(topBottom, menuBottom + 8) + 6) return topDock;
    const footerTop = footer.getBoundingClientRect().top;
    const bottomTop = Math.min(bottomDock.getBoundingClientRect().top, footerTop);
    if (pointer.clientY >= bottomTop - 16 && pointer.clientY <= footerTop + 4) return bottomDock;
    const row = desktopRow.getBoundingClientRect();
    if (pointer.clientY >= row.top && pointer.clientY <= row.bottom) {
      if (pointer.clientX <= row.left + Math.max(16, leftDock.offsetWidth)) return leftDock;
      if (pointer.clientX >= row.right - Math.max(16, rightDock.offsetWidth)) return rightDock;
    }
    return null;
  }

  function choiceFor(id) {
    return choices.find((choice) => choice.dataset.toolbarId === id);
  }

  function setToolbarVisible(id, visible) {
    const choice = choiceFor(id);
    if (!choice) return;
    choice.checked = visible;
    sync();
    saveLayout();
  }

  for (const panel of toolbars) {
    const handle = panel.querySelector("[data-window-handle]");
    const home = document.getElementById(panel.dataset.dockHome);
    handle.tabIndex = 0;
    handle.setAttribute("role", "button");
    handle.setAttribute("aria-label", `Move ${panel.getAttribute("aria-label")} toolbar`);
    handle.title = "Drag to float or dock. Double-click to float or dock. Arrow keys move; Shift + arrow docks; Home docks.";

    panel.querySelector("[data-toolbar-close]")?.addEventListener("click", () => setToolbarVisible(panel.id, false));
    handle.addEventListener("dblclick", () => {
      if (panel.classList.contains("is-floating")) {
        dock(panel, document.getElementById(panel.dataset.lastDock) ?? home);
      } else {
        const { left, top } = panel.getBoundingClientRect();
        float(panel, left + 8, top + 32);
      }
      saveLayout();
    });
    handle.addEventListener("keydown", (event) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (event.shiftKey) {
        const zone = { ArrowLeft: leftDock, ArrowRight: rightDock, ArrowUp: topDock, ArrowDown: bottomDock }[event.key];
        if (zone) {
          event.preventDefault();
          dock(panel, zone);
          handle.focus();
          saveLayout();
        }
        return;
      }
      if (event.key === "Home" || event.key === "Enter") {
        event.preventDefault();
        dock(panel, home);
        handle.focus();
        saveLayout();
        return;
      }
      const offset = { ArrowLeft: [-12, 0], ArrowRight: [12, 0], ArrowUp: [0, -12], ArrowDown: [0, 12] }[event.key];
      if (!offset) return;
      event.preventDefault();
      const { left, top } = panel.getBoundingClientRect();
      float(panel, left + offset[0], top + offset[1]);
      saveLayout();
    });
    handle.addEventListener("pointerdown", (event) => {
      if (event.button !== 0 || !event.isPrimary) return;
      event.preventDefault();
      const { pointerId, clientX, clientY } = event;
      const { left, top } = panel.getBoundingClientRect();
      let moved = false;

      function drag(pointer) {
        if (pointer.pointerId !== pointerId) return;
        const dx = pointer.clientX - clientX;
        const dy = pointer.clientY - clientY;
        if (!moved && Math.hypot(dx, dy) < 5) return;
        if (!moved && !panel.classList.contains("is-floating")) float(panel, left + dx, top + dy);
        else moveToolbar(panel, left + dx, top + dy);
        const zone = dropZone(pointer);
        desktopRow.dataset.dockPreview = zone === leftDock ? "left" : zone === rightDock ? "right" : "";
        moved = true;
      }

      function finish(pointer) {
        if (pointer.pointerId !== pointerId) return;
        handle.removeEventListener("pointermove", drag);
        handle.removeEventListener("pointerup", finish);
        handle.removeEventListener("lostpointercapture", finish);
        delete desktopRow.dataset.dockPreview;
        const zone = moved && pointer.type === "pointerup" && dropZone(pointer);
        if (zone) dock(panel, zone);
        if (moved) saveLayout();
      }

      handle.setPointerCapture(pointerId);
      handle.addEventListener("pointermove", drag);
      handle.addEventListener("pointerup", finish);
      handle.addEventListener("lostpointercapture", finish);
    });
  }

  function applyTooltips() {
    for (const tool of document.querySelectorAll(".tool, #database-combo")) {
      const label = tool.getAttribute("aria-label");
      if (showTips.checked && label) tool.title = label;
      else tool.removeAttribute("title");
    }
  }

  settings.addEventListener("change", (event) => {
    if (event.target === largeButtons) document.body.classList.toggle("large-buttons", largeButtons.checked);
    if (event.target === showTips) applyTooltips();
    sync();
    saveLayout();
  });
  document.getElementById("reset-toolbars").addEventListener("click", () => {
    for (const choice of choices) {
      choice.checked = !choice.hasAttribute("data-default-hidden");
      dock(document.getElementById(choice.dataset.toolbarId), topDock);
    }
    sync();
    saveLayout();
  });

  // MDI child windows inside _SCREEN -----------------------------------------
  function screenSize() {
    return { w: Math.max(240, screen.clientWidth), h: Math.max(160, screen.clientHeight) };
  }

  const defaults = {
    "project-manager": () => ({ x: 8, y: 8, w: 440, h: 320 }),
    "command-window": (s) => ({ x: Math.max(8, s.w - 428), y: 8, w: Math.min(420, s.w - 16), h: 170 }),
    "form-designer": (s) => ({ x: 64, y: 48, w: Math.min(660, s.w - 380), h: Math.min(480, s.h - 64) }),
    "designer-properties": (s) => ({ x: Math.max(8, s.w - 296), y: 48, w: 288, h: Math.min(420, s.h - 64) }),
    "data-environment-window": (s) => ({ x: Math.max(8, s.w - 368), y: Math.max(8, Math.min(480, s.h - 268)), w: Math.min(360, s.w - 16), h: Math.min(260, s.h - 16) }),
    "code-editor": (s) => ({ x: 88, y: 32, w: Math.min(720, s.w - 112), h: Math.min(460, s.h - 48) }),
    "browse-window": (s) => ({ x: 120, y: 72, w: Math.min(620, s.w - 144), h: Math.min(320, s.h - 96) }),
    "live-form-window": (s) => ({ x: 110, y: 56, w: Math.min(540, s.w - 140), h: Math.min(400, s.h - 96) }),
    "data-session": (s) => ({ x: Math.max(8, s.w - 372), y: Math.max(8, Math.min(190, s.h - 268)), w: 360, h: 260 }),
    "document-view": (s) => ({ x: Math.max(8, s.w - 268), y: 8, w: 260, h: Math.min(380, s.h - 16) }),
    "table-designer": (s) => ({ x: 96, y: 40, w: Math.min(600, s.w - 120), h: Math.min(360, s.h - 56) }),
    "menu-designer": (s) => ({ x: 112, y: 52, w: Math.min(680, s.w - 136), h: Math.min(440, s.h - 68) }),
    "class-designer": (s) => ({ x: 80, y: 44, w: Math.min(680, s.w - 104), h: Math.min(420, s.h - 60) }),
    "query-designer": (s) => ({ x: 112, y: 64, w: Math.min(660, s.w - 136), h: Math.min(410, s.h - 80) }),
    "report-designer": (s) => ({ x: 74, y: 44, w: Math.min(740, s.w - 98), h: Math.min(518, s.h - 60) }),
    "code-references": (s) => ({ x: 94, y: 76, w: Math.min(730, s.w - 118), h: Math.min(400, s.h - 92) }),
    "class-browser": (s) => ({ x: 96, y: 54, w: Math.min(700, s.w - 120), h: Math.min(436, s.h - 70) }),
    "toolbox-window": (s) => ({ x: Math.max(8, s.w - 278), y: 36, w: Math.min(258, s.w - 16), h: Math.min(370, s.h - 52) }),
    "debugger-window": (s) => ({ x: 24, y: 20, w: Math.min(900, s.w - 48), h: Math.min(580, s.h - 36) }),
    "report-preview": (s) => ({ x: 56, y: 28, w: Math.min(720, s.w - 80), h: Math.min(560, s.h - 44) }),
  };

  function defaultBounds(win) {
    const s = screenSize();
    const bounds = (defaults[win.id] ?? (() => ({ x: 32, y: 32, w: 420, h: 300 })))(s);
    return { ...bounds, w: Math.max(180, bounds.w), h: Math.max(80, bounds.h) };
  }

  function setPosition(win, x, y) {
    const s = screenSize();
    const width = win.offsetWidth || 200;
    const left = Math.round(Math.min(s.w - 40, Math.max(40 - width, x)));
    const top = Math.round(Math.min(s.h - 18, Math.max(0, y)));
    win.style.left = `${left}px`;
    win.style.top = `${top}px`;
  }

  function applyBounds(win, bounds) {
    win.style.width = `${Math.round(bounds.w)}px`;
    win.style.height = `${Math.round(bounds.h)}px`;
    applied.set(win, { w: Math.round(bounds.w), h: Math.round(bounds.h) });
    setPosition(win, bounds.x, bounds.y);
  }

  function clampWindow(win) {
    if (win.classList.contains("is-maximized")) return;
    setPosition(win, win.offsetLeft, win.offsetTop);
  }

  function remember(win) {
    if (win.classList.contains("is-maximized") || win.classList.contains("is-minimized")) return;
    const previous = geometry[win.id] ?? defaultBounds(win);
    geometry[win.id] = {
      x: win.offsetLeft,
      y: win.offsetTop,
      w: win.classList.contains("is-collapsed") ? previous.w : parseFloat(win.style.width) || win.offsetWidth,
      h: win.classList.contains("is-collapsed") ? previous.h : parseFloat(win.style.height) || win.offsetHeight,
    };
  }

  function place(win) {
    const saved = geometry[win.id];
    applyBounds(win, saved ?? defaultBounds(win));
  }

  function openWindows() {
    return windows.filter((win) => win.open).sort((a, b) => (Number(a.style.zIndex) || 0) - (Number(b.style.zIndex) || 0));
  }

  function markActive(win) {
    active = win;
    for (const item of windows) item.classList.toggle("is-active", item === win);
    document.dispatchEvent(new CustomEvent("mdi-activate", { detail: { window: win } }));
    window.refreshWorkspaceMenus?.();
  }

  function activate(win) {
    if (!win?.open) return;
    if (active === win && Number(win.style.zIndex) === zTop) return;
    if (zTop > 5000) {
      zTop = 1;
      for (const item of openWindows()) item.style.zIndex = String(++zTop);
    }
    win.style.zIndex = String(++zTop);
    markActive(win);
  }

  function focusWindow(win) {
    if (!win?.open || win.contains(document.activeElement)) return;
    const target = win.querySelector(".tree [tabindex='0'], textarea:not([disabled]), .mdi-body input:not([disabled]), .mdi-body select:not([disabled])")
      ?? win.querySelector("[data-window-handle]");
    target?.focus({ preventScroll: true });
  }

  function openWindow(win, focus = true) {
    if (typeof win === "string") win = document.getElementById(win);
    if (!win) return;
    if (!win.open) win.show();
    activate(win);
    if (win.classList.contains("is-minimized")) toggleMinimized(win);
    if (focus) focusWindow(win);
  }

  function closeWindow(win) {
    if (typeof win === "string") win = document.getElementById(win);
    if (win?.open) win.close();
  }

  function setCaptionIcon(button, icon, label) {
    button.querySelector("use")?.setAttribute("href", `#icon-${icon}`);
    button.setAttribute("aria-label", label);
  }

  function windowName(win) {
    return document.getElementById(win.getAttribute("aria-labelledby"))?.textContent ?? "window";
  }

  function toggleMaximized(win) {
    if (win.classList.contains("is-minimized")) toggleMinimized(win);
    const maximized = win.classList.toggle("is-maximized");
    const button = win.querySelector("[data-mdi-maximize]");
    if (button) setCaptionIcon(button, maximized ? "restore" : "maximize", `${maximized ? "Restore" : "Maximize"} ${windowName(win)}`);
    activate(win);
  }

  function toggleMinimized(win) {
    const minimized = !win.classList.contains("is-minimized");
    if (minimized) {
      remember(win);
      restoreBounds.set(win, geometry[win.id] ?? defaultBounds(win));
      win.classList.remove("is-maximized");
      win.classList.add("is-minimized");
      const index = openWindows().filter((item) => item.classList.contains("is-minimized")).indexOf(win);
      const s = screenSize();
      win.style.left = `${2 + Math.max(0, index) * 170}px`;
      win.style.top = `${s.h - 26}px`;
    } else {
      win.classList.remove("is-minimized");
      applyBounds(win, restoreBounds.get(win) ?? geometry[win.id] ?? defaultBounds(win));
    }
    const button = win.querySelector("[data-mdi-minimize]");
    if (button) setCaptionIcon(button, minimized ? "restore" : "minimize", `${minimized ? "Restore" : "Minimize"} ${windowName(win)}`);
  }

  function cascade() {
    let offset = 0;
    for (const win of openWindows()) {
      win.classList.remove("is-maximized", "is-minimized");
      const bounds = geometry[win.id] ?? defaultBounds(win);
      applyBounds(win, { ...bounds, x: 6 + offset, y: 6 + offset });
      remember(win);
      offset += 22;
    }
    saveLayout();
  }

  function cycle() {
    const list = openWindows();
    if (!list.length) return;
    const next = list[0];
    activate(next);
    focusWindow(next);
  }

  for (const win of windows) {
    const bar = win.querySelector(".mdi-titlebar");
    const title = win.querySelector("[data-window-handle]");
    title.tabIndex = 0;
    title.title = "Drag to move. Arrow keys move; Home restores the default position.";

    win.addEventListener("pointerdown", () => activate(win), true);
    win.addEventListener("focusin", () => activate(win));
    win.querySelector("[data-mdi-maximize]")?.addEventListener("click", () => toggleMaximized(win));
    win.querySelector("[data-mdi-minimize]")?.addEventListener("click", () => toggleMinimized(win));
    win.querySelector("[data-mdi-close]")?.addEventListener("click", () => {
      const request = new CustomEvent("mdi-close", { cancelable: true });
      if (win.dispatchEvent(request)) win.close();
    });

    bar.addEventListener("dblclick", (event) => {
      if (event.target.closest("button")) return;
      if (win.classList.contains("is-minimized")) toggleMinimized(win);
      else if (win.querySelector("[data-mdi-maximize]")) toggleMaximized(win);
    });
    bar.addEventListener("pointerdown", (event) => {
      if (event.button !== 0 || !event.isPrimary || event.target.closest("button")) return;
      if (win.classList.contains("is-maximized")) return;
      event.preventDefault();
      const { pointerId, clientX, clientY } = event;
      const left = win.offsetLeft;
      const top = win.offsetTop;
      let moved = false;

      function drag(pointer) {
        if (pointer.pointerId !== pointerId) return;
        const dx = pointer.clientX - clientX;
        const dy = pointer.clientY - clientY;
        if (!moved && Math.hypot(dx, dy) < 3) return;
        moved = true;
        setPosition(win, left + dx, top + dy);
      }

      function finish(pointer) {
        if (pointer.pointerId !== pointerId) return;
        bar.removeEventListener("pointermove", drag);
        bar.removeEventListener("pointerup", finish);
        bar.removeEventListener("lostpointercapture", finish);
        if (moved) {
          remember(win);
          saveLayout();
        }
      }

      bar.setPointerCapture(pointerId);
      bar.addEventListener("pointermove", drag);
      bar.addEventListener("pointerup", finish);
      bar.addEventListener("lostpointercapture", finish);
    });
    title.addEventListener("keydown", (event) => {
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      if (event.key === "Home") {
        event.preventDefault();
        delete geometry[win.id];
        win.classList.remove("is-maximized");
        place(win);
        saveLayout();
        return;
      }
      const offset = { ArrowLeft: [-12, 0], ArrowRight: [12, 0], ArrowUp: [0, -12], ArrowDown: [0, 12] }[event.key];
      if (!offset || win.classList.contains("is-maximized")) return;
      event.preventDefault();
      setPosition(win, win.offsetLeft + offset[0], win.offsetTop + offset[1]);
      remember(win);
      saveLayout();
    });

    new MutationObserver(() => {
      if (win.open) {
        place(win);
        activate(win);
      } else {
        win.classList.remove("is-minimized", "is-collapsed", "is-docked-strip");
        if (active === win) {
          const remaining = openWindows();
          markActive(remaining.at(-1) ?? null);
        }
      }
      if (win === designer) sync();
      window.refreshWorkspaceMenus?.();
    }).observe(win, { attributes: true, attributeFilter: ["open"] });
  }

  const sizes = new ResizeObserver((entries) => {
    let changed = false;
    for (const { target: win } of entries) {
      if (!win.open || win.classList.contains("is-maximized") || win.classList.contains("is-minimized") ||
          win.classList.contains("is-collapsed")) continue;
      const w = Math.round(parseFloat(win.style.width));
      const h = Math.round(parseFloat(win.style.height));
      const last = applied.get(win);
      if (!Number.isFinite(w) || !Number.isFinite(h) || (last && last.w === w && last.h === h)) continue;
      applied.set(win, { w, h });
      remember(win);
      changed = true;
    }
    if (changed) {
      clearTimeout(saveTimer);
      saveTimer = setTimeout(saveLayout, 250);
    }
  });
  for (const win of windows) sizes.observe(win);

  // Layout persistence --------------------------------------------------------
  function saveLayout() {
    const panels = {};
    for (const panel of toolbars) {
      if (panel.classList.contains("is-floating")) {
        panels[panel.id] = { x: parseFloat(panel.style.left), y: parseFloat(panel.style.top) };
      } else if (toolbarDocks.includes(panel.parentElement)) {
        panels[panel.id] = { dock: panel.parentElement.id };
      }
    }
    const hiddenToolbars = choices.filter((choice) => !choice.checked).map((choice) => choice.dataset.toolbarId);
    const shownToolbars = choices.filter((choice) => choice.checked).map((choice) => choice.dataset.toolbarId);
    const payload = JSON.stringify({
      version: 1, panels, hiddenToolbars, shownToolbars, propertiesHidden, windows: geometry,
      largeButtons: largeButtons.checked, tooltips: showTips.checked,
    });
    try {
      if (bridge) bridge.postMessage(payload);
      else localStorage.setItem(storageKey, payload);
    } catch {
      // The layout remains usable when browser storage is unavailable.
    }
  }

  function finite(value, limit = 100000) {
    return Number.isFinite(value) ? Math.min(limit, Math.max(-limit, value)) : null;
  }

  function restoreLayout() {
    let saved;
    try {
      const payload = bridge ? window.heritageWorkspaceLayout : localStorage.getItem(storageKey);
      if (typeof payload === "string" && payload.length <= 8192) saved = JSON.parse(payload);
    } catch {
      return;
    }
    if (saved?.version !== 1) return;
    for (const choice of choices) {
      const id = choice.dataset.toolbarId;
      // Toolbars hidden by default (Layout) stay hidden unless a saved layout explicitly shows them.
      choice.checked = choice.hasAttribute("data-default-hidden")
        ? Array.isArray(saved.shownToolbars) && saved.shownToolbars.includes(id)
        : !Array.isArray(saved.hiddenToolbars) || !saved.hiddenToolbars.includes(id);
    }
    propertiesHidden = saved.propertiesHidden === true;
    largeButtons.checked = saved.largeButtons === true;
    showTips.checked = saved.tooltips !== false;
    document.body.classList.toggle("large-buttons", largeButtons.checked);
    for (const panel of toolbars) {
      const placement = saved.panels?.[panel.id];
      const zone = toolbarDocks.find((item) => item.id === placement?.dock);
      if (zone) dock(panel, zone);
      else if (finite(placement?.x) !== null && finite(placement?.y) !== null) {
        float(panel, Math.max(0, finite(placement.x)), Math.max(0, finite(placement.y)));
      }
    }
    for (const win of windows) {
      const bounds = saved.windows?.[win.id];
      const values = ["x", "y", "w", "h"].map((key) => finite(bounds?.[key], 20000));
      if (values.every((value) => value !== null)) {
        geometry[win.id] = { x: values[0], y: values[1], w: Math.max(180, values[2]), h: Math.max(60, values[3]) };
      }
    }
  }

  restoreLayout();
  applyTooltips();
  sync();
  loadIcons();
  const observer = new ResizeObserver(() => sync());
  for (const element of [screen, menubar, footer]) observer.observe(element);

  window.workspaceWindows = {
    sync,
    saveLayout,
    showToolbars() { settings.showModal(); },
    open: openWindow,
    close: closeWindow,
    activate(win) {
      if (typeof win === "string") win = document.getElementById(win);
      activate(win);
      focusWindow(win);
    },
    get active() { return active; },
    windows: () => windows.filter((win) => win.open),
    topmost(filter = () => true) { return openWindows().filter(filter).at(-1) ?? null; },
    cascade,
    cycle,
    toggleToolbar(id) { setToolbarVisible(id, !choiceFor(id)?.checked); },
    toolbarVisible(id) { return !document.getElementById(id)?.hidden; },
    get propertiesHidden() { return propertiesHidden; },
    set propertiesHidden(value) { propertiesHidden = Boolean(value); saveLayout(); },
    // VFP 9 Project Manager collapse: the window folds to its tab strip, docked under the toolbars.
    setCollapsed(win, folded) {
      if (win.classList.contains("is-collapsed") === folded) return folded;
      if (folded) {
        if (win.classList.contains("is-minimized")) toggleMinimized(win);
        win.classList.remove("is-maximized");
        remember(win);
        restoreBounds.set(win, geometry[win.id] ?? defaultBounds(win));
        win.classList.add("is-collapsed", "is-docked-strip");
      } else {
        win.classList.remove("is-collapsed", "is-docked-strip");
        applyBounds(win, restoreBounds.get(win) ?? geometry[win.id] ?? defaultBounds(win));
      }
      activate(win);
      return folded;
    },
    toggleCollapsed(win) {
      return this.setCollapsed(win, !win.classList.contains("is-collapsed"));
    },
  };
})();
