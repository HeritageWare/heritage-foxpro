(() => {
  "use strict";

  const windows = document.querySelectorAll("[data-workspace-window]");
  const topDock = document.getElementById("toolbar-dock-top");
  const bottomDock = document.getElementById("toolbar-dock-bottom");
  const leftDock = document.getElementById("toolbar-dock-left");
  const rightDock = document.getElementById("toolbar-dock-right");
  const toolbarDocks = [topDock, bottomDock, leftDock, rightDock];
  const workspaceRow = document.querySelector(".workspace-row");
  const designer = document.getElementById("form-designer");
  const menubar = document.getElementById("workspace-menus");
  const header = document.querySelector(".app-header");
  const footer = document.querySelector(".window-status");
  const settings = document.getElementById("toolbar-settings");
  const choices = settings.querySelectorAll("[data-toolbar-id]");
  const properties = document.getElementById("designer-properties");
  const bridge = window.webkit?.messageHandlers?.workspaceLayout;
  const storageKey = "heritageFoxPro.workspaceLayout";
  const inset = 8;

  function move(panel, x, y) {
    if (!panel.getClientRects().length) {
      panel.style.left = `${x}px`;
      panel.style.top = `${y}px`;
      return;
    }
    const minTop = Math.max(inset, menubar.getBoundingClientRect().bottom + 2);
    const maxLeft = Math.max(inset, innerWidth - panel.offsetWidth - inset);
    const maxTop = Math.max(minTop, innerHeight - panel.offsetHeight - inset);
    panel.style.left = `${Math.min(maxLeft, Math.max(inset, x))}px`;
    panel.style.top = `${Math.min(maxTop, Math.max(minTop, y))}px`;
  }

  function layout() {
    const top = Math.max(inset, header.getBoundingClientRect().bottom + inset);
    const bottom = Math.max(inset, innerHeight - bottomDock.getBoundingClientRect().top + inset);
    designer.style.setProperty("--designer-top", `${top}px`);
    designer.style.setProperty("--designer-bottom", `${bottom}px`);
    designer.style.setProperty("--designer-left", `${leftDock.offsetWidth}px`);
    designer.style.setProperty("--designer-right", `${rightDock.offsetWidth}px`);
    for (const panel of windows) {
      if (!panel.classList.contains("is-floating") || !panel.getClientRects().length) continue;
      const { left, top } = panel.getBoundingClientRect();
      move(panel, left, top);
    }
  }

  function sync() {
    for (const choice of choices) {
      const toolbar = document.getElementById(choice.dataset.toolbarId);
      toolbar.hidden = !choice.checked || (choice.hasAttribute("data-designer-toolbar") && !designer.open);
    }
    layout();
  }

  function updateToggle(panel) {
    const toggle = panel.querySelector(":scope > [data-dock-toggle], :scope > header > [data-dock-toggle]");
    if (!toggle) return;
    const label = panel.getAttribute("aria-label")
      ?? document.getElementById(panel.getAttribute("aria-labelledby")).textContent;
    const action = panel.classList.contains("is-floating") ? "Dock" : "Float";
    toggle.textContent = action;
    toggle.setAttribute("aria-label", `${action} ${label}`);
  }

  function dock(panel, zone) {
    if (zone && panel.parentElement !== zone) {
      const order = Array.from(windows);
      const next = Array.from(zone.children).find((child) => order.indexOf(child) > order.indexOf(panel));
      zone.insertBefore(panel, next ?? null);
    }
    panel.classList.remove("is-floating");
    panel.style.removeProperty("left");
    panel.style.removeProperty("top");
    updateToggle(panel);
    layout();
  }

  function float(panel, x, y) {
    panel.classList.add("is-floating");
    updateToggle(panel);
    move(panel, x, y);
  }

  function saveLayout() {
    const panels = {};
    for (const panel of windows) {
      if (panel.classList.contains("is-floating")) {
        panels[panel.id] = { x: parseFloat(panel.style.left), y: parseFloat(panel.style.top) };
      } else if (toolbarDocks.includes(panel.parentElement)) {
        panels[panel.id] = { dock: panel.parentElement.id };
      }
    }
    const hiddenToolbars = Array.from(choices).filter((choice) => !choice.checked)
      .map((choice) => choice.dataset.toolbarId);
    const payload = JSON.stringify({ version: 1, panels, hiddenToolbars, propertiesHidden: properties.hidden });
    try {
      if (bridge) bridge.postMessage(payload);
      else localStorage.setItem(storageKey, payload);
    } catch {
      // The layout remains usable when browser storage is unavailable.
    }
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
      choice.checked = !Array.isArray(saved.hiddenToolbars) ||
        !saved.hiddenToolbars.includes(choice.dataset.toolbarId);
    }
    properties.hidden = saved.propertiesHidden === true;
    for (const panel of windows) {
      const placement = saved.panels?.[panel.id];
      const zone = toolbarDocks.find((item) => item.id === placement?.dock);
      if (zone && panel.dataset.dockHome === topDock.id) dock(panel, zone);
      else if (Number.isFinite(placement?.x) && Number.isFinite(placement?.y)) {
        float(panel, Math.min(100000, Math.max(0, placement.x)), Math.min(100000, Math.max(0, placement.y)));
      }
    }
  }

  function dropZone(panel, event) {
    if (panel.dataset.dockHome === topDock.id) {
      const { top, bottom: rowBottom } = workspaceRow.getBoundingClientRect();
      if (event.clientY >= top && event.clientY < rowBottom - 24) {
        if (event.clientX <= Math.max(28, leftDock.offsetWidth)) return leftDock;
        if (event.clientX >= innerWidth - Math.max(28, rightDock.offsetWidth)) return rightDock;
      }
      if (event.clientY >= menubar.getBoundingClientRect().bottom &&
          event.clientY <= header.getBoundingClientRect().bottom + inset) return topDock;
      const bottom = footer.getBoundingClientRect().top;
      if (event.clientY >= bottomDock.getBoundingClientRect().top - 24 &&
          event.clientY <= bottom) return bottomDock;
    } else if (panel.dataset.dockHome) {
      const bounds = document.getElementById(panel.dataset.dockHome).getBoundingClientRect();
      const { clientX, clientY } = event;
      const inside = clientX >= bounds.left && clientX <= bounds.right &&
        clientY >= bounds.top && clientY <= bounds.bottom;
      if (inside && (clientX >= bounds.right - 36 || clientY >= bounds.bottom - 24)) {
        return document.getElementById(panel.dataset.dockHome);
      }
    }
    return null;
  }

  for (const panel of windows) {
    const handle = panel.querySelector("[data-window-handle]");
    const home = document.getElementById(panel.dataset.dockHome);
    const toolbar = home === topDock;
    const toggle = panel.querySelector(":scope > [data-dock-toggle], :scope > header > [data-dock-toggle]");
    handle.tabIndex = 0;
    handle.title = "Drag or use the arrow keys to move. Double-click or press Home to restore.";
    if (toolbar) handle.title += " Shift + arrow docks to that edge.";
    updateToggle(panel);

    toggle?.addEventListener("click", () => {
      if (panel.classList.contains("is-floating")) {
        dock(panel, home);
        toggle.focus();
      } else {
        const { left, top, height } = panel.getBoundingClientRect();
        const y = top + Math.min(height, 40);
        float(panel, left, y);
        if (designer.open && panel.parentElement === topDock) {
          layout();
          const title = designer.querySelector(":scope > .designer-toolbar");
          move(panel, left, Math.max(y, title.getBoundingClientRect().bottom + inset));
        }
      }
      saveLayout();
    });
    handle.addEventListener("dblclick", () => {
      dock(panel, home);
      saveLayout();
    });
    handle.addEventListener("keydown", (event) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (toolbar && event.shiftKey) {
        const zone = { ArrowLeft: leftDock, ArrowRight: rightDock, ArrowUp: topDock, ArrowDown: bottomDock }[event.key];
        if (zone) {
          event.preventDefault();
          dock(panel, zone);
          handle.focus();
          saveLayout();
        }
        return;
      }
      if (event.shiftKey) return;
      if (event.key === "Home") {
        event.preventDefault();
        dock(panel, home);
        handle.focus();
        saveLayout();
        return;
      }
      const offset = {
        ArrowLeft: [-12, 0], ArrowRight: [12, 0], ArrowUp: [0, -12], ArrowDown: [0, 12],
      }[event.key];
      if (!offset) return;
      event.preventDefault();
      const { left, top } = panel.getBoundingClientRect();
      float(panel, left + offset[0], top + offset[1]);
      saveLayout();
    });
    handle.addEventListener("pointerdown", (event) => {
      if (event.button !== 0 || !event.isPrimary) return;
      const { pointerId, clientX, clientY } = event;
      const { left, top } = panel.getBoundingClientRect();
      let moved = false;

      function drag(pointer) {
        if (pointer.pointerId !== pointerId) return;
        const dx = pointer.clientX - clientX;
        const dy = pointer.clientY - clientY;
        if (!moved && Math.hypot(dx, dy) < 5) return;
        if (!moved && !panel.classList.contains("is-floating")) float(panel, left + dx, top + dy);
        else move(panel, left + dx, top + dy);
        if (toolbar) {
          const zone = dropZone(panel, pointer);
          workspaceRow.dataset.dockPreview = zone === leftDock ? "left" : zone === rightDock ? "right" : "";
        }
        moved = true;
      }

      function finish(pointer) {
        if (pointer.pointerId !== pointerId) return;
        handle.removeEventListener("pointermove", drag);
        handle.removeEventListener("pointerup", finish);
        handle.removeEventListener("lostpointercapture", finish);
        delete workspaceRow.dataset.dockPreview;
        const zone = moved && pointer.type === "pointerup" && dropZone(panel, pointer);
        if (zone) {
          const hadFocus = document.activeElement === handle;
          dock(panel, zone);
          if (hadFocus) handle.focus();
        }
        if (moved) saveLayout();
      }

      handle.setPointerCapture(pointerId);
      handle.addEventListener("pointermove", drag);
      handle.addEventListener("pointerup", finish);
      handle.addEventListener("lostpointercapture", finish);
    });
  }

  settings.addEventListener("change", () => {
    sync();
    saveLayout();
  });
  document.getElementById("reset-toolbars").addEventListener("click", () => {
    for (const choice of choices) {
      choice.checked = true;
      const toolbar = document.getElementById(choice.dataset.toolbarId);
      dock(toolbar, topDock);
    }
    sync();
    saveLayout();
  });

  restoreLayout();
  sync();
  const observer = new ResizeObserver(layout);
  for (const element of [header, bottomDock, leftDock, rightDock, menubar, footer]) observer.observe(element);
  window.addEventListener("resize", layout);
  window.workspaceWindows = { sync, saveLayout, showToolbars() { settings.showModal(); } };
})();
