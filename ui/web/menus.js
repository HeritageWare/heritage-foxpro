(() => {
  "use strict";

  const bar = document.getElementById("workspace-menus");
  const toolbarButtons = document.querySelectorAll("[data-toolbar-action]");
  const native = window.webkit?.messageHandlers;
  const editor = new Set(["undo", "redo", "cut", "copy", "paste", "clear", "select-all"]);
  const editName = { "select-all": "selectAll", clear: "delete" };
  const platform = navigator.userAgentData?.platform ?? navigator.platform ?? "";
  const mac = /^(mac|iphone|ipad|ipod)/i.test(platform) || platform === "macOS";
  // Shortcut labels follow the host platform: ⌘ on macOS, Ctrl+ elsewhere.
  const shortcuts = {
    new: { key: "N" }, open: { key: "O" }, close: { key: "W" }, save: { key: "S" },
    undo: { key: "Z" }, redo: mac ? { key: "Z", shift: true } : { key: "R" },
    cut: { key: "X" }, copy: { key: "C" }, paste: { key: "V" }, "select-all": { key: "A" },
    "source-find": { key: "F" }, "source-line": { key: "G" }, do: { key: "D" },
    command: { key: "F2", fixed: "Ctrl+F2" }, "window-cycle": { key: "F1", fixed: "Ctrl+F1" },
  };
  const keys = { n: "new", o: "open", w: "close", s: "save", f: "source-find", g: "source-line", d: "do" };
  const workspace = window.menuWorkspace;
  // Heritage extension: View → Modern / Classic (VFP 9) theme. Appearance only; layout and state are untouched.
  const themeKey = "heritage.vfp.theme";
  const themes = ["modern", "classic"];
  let catalog;
  let opened;
  let focusBeforeMenu;
  let lastTarget = null;
  let refreshFrame = 0;

  function currentTheme() {
    const theme = document.documentElement.dataset.theme;
    return themes.includes(theme) ? theme : "modern";
  }

  function applyTheme(theme, persist = false) {
    if (!themes.includes(theme)) return;
    document.documentElement.dataset.theme = theme;
    if (!persist) return;
    try {
      localStorage.setItem(themeKey, theme);
    } catch {
      // Storage can be unavailable (private mode, quota); the theme still applies for this session.
    }
  }

  function storedTheme() {
    try {
      return localStorage.getItem(themeKey);
    } catch {
      return null;
    }
  }

  applyTheme(themes.includes(storedTheme()) ? storedTheme() : "modern");
  window.addEventListener("storage", (event) => {
    if (event.key === themeKey) applyTheme(themes.includes(event.newValue) ? event.newValue : "modern");
  });

  function shortcutLabel(action) {
    const shortcut = shortcuts[action];
    if (!shortcut) return "";
    if (shortcut.fixed) return mac ? shortcut.fixed.replace("Ctrl+", "⌃") : shortcut.fixed;
    return mac ? `${shortcut.shift ? "⇧" : ""}⌘${shortcut.key}` : `Ctrl+${shortcut.shift ? "Shift+" : ""}${shortcut.key}`;
  }

  function commandModifier(event) {
    return mac ? event.metaKey || event.ctrlKey : event.ctrlKey && !event.metaKey;
  }

  function node(tag, text, className) {
    const element = document.createElement(tag);
    if (text) element.textContent = text;
    if (className) element.className = className;
    return element;
  }

  function icon(name) {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("class", "vfp-icon");
    svg.setAttribute("viewBox", "0 0 16 16");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");
    const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
    use.setAttribute("href", `#icon-${name}`);
    svg.append(use);
    return svg;
  }

  function contextAllows(context, state) {
    if (!context) return true;
    return state[context] === true;
  }

  function editable(target) {
    return target?.matches?.("textarea:not([readonly]):not([disabled]), input:not([readonly]):not([disabled]):not([type=button]):not([type=checkbox]):not([type=radio]), [contenteditable=true]");
  }

  function enabled(action, state, target) {
    if (!action) return false;
    if (editor.has(action)) {
      const selection = (typeof target?.selectionStart === "number" && target.selectionStart !== target.selectionEnd)
        || Boolean(document.getSelection()?.toString());
      if (action === "copy") return selection;
      if (action === "select-all") return Boolean(editable(target) || target?.matches?.("pre, [role=log]"));
      if (action === "cut" || action === "clear") return Boolean(editable(target) && selection);
      if (action === "undo" || action === "redo") return Boolean(editable(target) && target.value.length > 0);
      return Boolean(editable(target));
    }
    if (action.startsWith("window:") || action.startsWith("theme:")) return true;
    if (action.startsWith("source-")) return state.codeEditor;
    switch (action) {
      case "new": return state.canCreate;
      case "open": return state.canOpen;
      case "close": return state.active;
      case "close-all": return state.active && !state.busy;
      case "save": case "revert": return state.dirty;
      case "exit": return state.desktop;
      case "do": return state.hasPrograms && !state.busy;
      case "project": return state.project;
      case "project-add": case "project-plan": case "project-new": return state.project;
      case "project-remove": return state.project && state.hasMember;
      case "project-main": return state.project && state.canSetMain;
      case "project-include": return state.project && state.memberExcluded;
      case "project-exclude": return state.project && state.canExclude;
      case "modify": return state.modifiable;
      case "modify-form": return state.formSelected;
      case "run-project": return state.runnableProject;
      case "run": return state.runnable;
      case "run-form": return state.designerRunnable;
      case "run-current": return state.canRunCurrent;
      case "browse": return state.table;
      case "properties": case "properties-toggle": case "data-environment": return state.designer;
      case "toggle-form-controls": case "layout-toolbar": return state.designer;
      case "tab-order": return state.designerControls;
      case "designer-delete": return state.designerSelection;
      case "align-left": case "align-right": case "align-top": case "align-bottom":
      case "center-horizontal": case "center-vertical": return state.designerSelection;
      case "same-width": case "same-height": return state.designerMultiple;
      case "document-view": case "toolbox": return true;
      case "code-references": case "class-browser": return state.project;
      case "debugger": return true;
      case "report-preview": return state.report;
      case "debug-resume": case "debug-over": case "debug-into": case "debug-cancel": return state.debugPaused;
      case "command-toggle": case "data-session": case "data-session-toggle": return true;
      case "code-window": return state.designer;
      case "window-cascade": case "window-cycle": return state.windows;
      case "window-clear": case "help": case "coverage": case "about": case "command": case "toolbars": return true;
      default: return false;
    }
  }

  function pressed(action, state) {
    switch (action) {
      case "command-toggle": return state.commandOpen;
      case "properties-toggle": return state.propertiesOpen;
      case "toggle-form-controls": return state.formControls;
      case "layout-toolbar": return state.layoutToolbar;
      case "data-session-toggle": return state.dataSessionOpen;
      case "toolbox": return state.toolboxOpen;
      default: return null;
    }
  }

  function focus(target) {
    if (target?.isConnected) target.focus({ preventScroll: true });
  }

  function closeMenu(restore = true) {
    if (!opened) return;
    opened.heading.setAttribute("aria-expanded", "false");
    opened.panel.hidden = true;
    if (restore) focus(focusBeforeMenu);
    opened = null;
  }

  function openDocumentation(url) {
    if (native?.openDocumentation) native.openDocumentation.postMessage(url);
    else window.open(url, "_blank", "noopener");
  }

  function dispatch(action, target) {
    if (!enabled(action, workspace.state(), target)) return;
    if (editor.has(action)) {
      focus(target);
      if (action === "select-all" && target?.matches?.("pre, [role=log]")) {
        const range = document.createRange();
        range.selectNodeContents(target);
        window.getSelection().removeAllRanges();
        window.getSelection().addRange(range);
      } else if (native?.editCommand) {
        native.editCommand.postMessage(action);
      } else {
        document.execCommand(editName[action] ?? action);
      }
      scheduleRefresh();
    } else if (action.startsWith("theme:")) {
      applyTheme(action.slice("theme:".length), true);
    } else if (action === "coverage") {
      window.coverageCatalog.open(catalog, openDocumentation);
    } else if (action === "about") {
      document.getElementById("about-workspace").showModal();
    } else if (action === "help") {
      openDocumentation("https://www.vfphelp.com/vfp9/index.htm");
    } else {
      workspace.activate(action);
    }
  }

  function refreshGroups() {
    refreshFrame = 0;
    const state = workspace.state();
    for (const group of groups) group.element.hidden = !contextAllows(group.source.context, state);
    for (const button of toolbarButtons) {
      const action = button.dataset.toolbarAction;
      button.disabled = !enabled(action, state, lastTarget);
      const toggle = pressed(action, state);
      if (toggle === null) button.removeAttribute("aria-pressed");
      else button.setAttribute("aria-pressed", String(toggle));
    }
  }

  function scheduleRefresh() {
    if (!refreshFrame) refreshFrame = requestAnimationFrame(refreshGroups);
  }

  for (const button of toolbarButtons) {
    // Toolbar buttons keep keyboard focus in the active editor, like Win32 toolbars.
    if (button.closest(".workspace-toolbar")) button.addEventListener("mousedown", (event) => event.preventDefault());
    button.addEventListener("click", () => dispatch(button.dataset.toolbarAction, lastTarget));
  }
  document.addEventListener("focusin", (event) => {
    if (!event.target.closest?.(".workspace-toolbar, #workspace-menus")) lastTarget = event.target;
    scheduleRefresh();
  });
  document.addEventListener("selectionchange", scheduleRefresh);

  function menuItem(label, action, state, entry = {}) {
    const button = node("button", null, "menu-item");
    const radio = action?.startsWith("theme:");
    button.type = "button";
    button.tabIndex = -1;
    button.setAttribute("role", radio ? "menuitemradio" : "menuitem");
    if (radio) button.setAttribute("aria-checked", String(Boolean(entry.checked)));
    const available = enabled(action, state, focusBeforeMenu);
    button.setAttribute("aria-disabled", String(!available));
    if (entry.note) button.title = entry.note;
    const iconCell = node("span", null, "menu-icon");
    iconCell.setAttribute("aria-hidden", "true");
    if (entry.checked) iconCell.append(node("span", "✓", "menu-check"));
    else if (entry.icon) iconCell.append(icon(entry.icon));
    button.append(iconCell, node("span", label, "menu-label"));
    const key = shortcutLabel(action);
    if (key) button.append(node("span", key, "menu-key"));
    if (entry.checked && !radio) button.setAttribute("aria-current", "true");
    button.addEventListener("click", () => {
      if (!available) return;
      const target = focusBeforeMenu;
      closeMenu();
      dispatch(action, target);
    });
    return button;
  }

  function openMenu(group, position = 0) {
    if (!opened) {
      const activeElement = document.activeElement;
      if (!bar.contains(activeElement)) focusBeforeMenu = activeElement;
    }
    closeMenu(false);
    refreshGroups();
    const state = workspace.state();
    const items = [];
    let separator = false;
    for (const entry of group.source.items) {
      if (!entry) { separator = true; continue; }
      if (!contextAllows(entry.context, state)) continue;
      if (separator && items.length) items.push(node("hr"));
      separator = false;
      const checked = entry.action?.startsWith("theme:") ? entry.action === `theme:${currentTheme()}` : entry.checked;
      items.push(menuItem(entry.title ?? entry.label, entry.action, state, { ...entry, checked }));
    }
    if (group.source.label === "Window") {
      const open = workspace.windows();
      if (open.length) items.push(node("hr"));
      open.forEach((item, index) => {
        items.push(menuItem(`${index + 1} ${item.title}`, `window:${item.id}`, state, { checked: item.active }));
      });
    }
    group.panel.replaceChildren(...items);
    group.heading.setAttribute("aria-expanded", "true");
    group.panel.hidden = false;
    group.panel.style.left = "";
    const overflow = group.panel.getBoundingClientRect().right - window.innerWidth + 4;
    if (overflow > 0) group.panel.style.left = `-${overflow}px`;
    opened = group;
    const actions = group.panel.querySelectorAll("button");
    focus(position < 0 ? actions[actions.length - 1] : actions[0]);
  }

  const groups = [];
  function renderBar() {
    for (const source of catalog.menus.filter((menu) => menu.context !== "reference")) {
      const element = node("div", null, "menu-group");
      element.setAttribute("role", "none");
      const heading = node("button", source.label, "menu-heading");
      heading.type = "button";
      heading.setAttribute("role", "menuitem");
      heading.setAttribute("aria-haspopup", "true");
      heading.setAttribute("aria-expanded", "false");
      const panel = node("div", null, "menu-panel");
      panel.id = `workspace-menu-${source.label.toLowerCase().replace(/\W+/g, "-")}`;
      panel.setAttribute("role", "menu");
      panel.setAttribute("aria-label", source.label);
      panel.hidden = true;
      heading.setAttribute("aria-controls", panel.id);
      element.append(heading, panel);
      const group = { source, element, heading, panel };
      groups.push(group);
      heading.addEventListener("pointerdown", () => {
        if (!bar.contains(document.activeElement)) focusBeforeMenu = document.activeElement;
      });
      heading.addEventListener("click", () => {
        if (opened === group) closeMenu();
        else openMenu(group);
      });
      heading.addEventListener("pointerenter", () => {
        if (opened && opened !== group) openMenu(group);
      });
      bar.append(element);
    }
    refreshGroups();
  }

  bar.addEventListener("focusin", (event) => {
    if (event.relatedTarget && !bar.contains(event.relatedTarget)) focusBeforeMenu = event.relatedTarget;
  });
  bar.addEventListener("keydown", (event) => {
    const group = groups.find((item) => item.element.contains(event.target));
    if (!group) return;
    const visible = groups.filter((item) => !item.element.hidden);
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      event.preventDefault();
      const delta = event.key === "ArrowRight" ? 1 : -1;
      const next = visible[(visible.indexOf(group) + delta + visible.length) % visible.length];
      if (opened) openMenu(next);
      else focus(next.heading);
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const direction = event.key === "ArrowDown" ? 1 : -1;
      if (opened !== group || event.target === group.heading) openMenu(group, direction < 0 ? -1 : 0);
      else {
        const actions = Array.from(group.panel.querySelectorAll("button"));
        focus(actions[(actions.indexOf(event.target) + direction + actions.length) % actions.length]);
      }
    } else if (event.key === "Escape") {
      event.preventDefault();
      closeMenu(false);
      focus(group.heading);
    } else if (event.key === "Tab") {
      closeMenu(false);
      focus(group.heading);
    }
  });
  document.addEventListener("pointerdown", (event) => {
    if (opened && !bar.contains(event.target)) closeMenu(false);
  });
  document.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.repeat || event.isComposing) return;
    let action = null;
    if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === "F2") action = "command";
    else if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === "F1") action = "window-cycle";
    else if (commandModifier(event) && !event.altKey && !event.shiftKey) action = keys[event.key.toLowerCase()] ?? null;
    if (!action || document.querySelector(".workspace-dialog[open]")) return;
    const target = document.activeElement;
    if (!enabled(action, workspace.state(), target)) return;
    event.preventDefault();
    closeMenu();
    dispatch(action, target);
  });
  window.refreshWorkspaceMenus = scheduleRefresh;
  window.workspaceShortcut = shortcutLabel;
  window.workspaceTheme = { get: currentTheme, set: (theme) => applyTheme(theme, true) };
  fetch("/menu-catalog.json").then((response) => {
    if (!response.ok) throw new Error("Menu catalog unavailable.");
    return response.json();
  }).then((data) => {
    catalog = data;
    renderBar();
  }).catch((error) => {
    bar.textContent = error.message;
  });
})();
