(() => {
  "use strict";

  const bar = document.getElementById("workspace-menus");
  const toolbarButtons = document.querySelectorAll("[data-toolbar-action]");
  const native = window.webkit?.messageHandlers;
  const editor = new Set(["undo", "redo", "cut", "copy", "paste", "clear", "select-all"]);
  const shortcut = { new: "N", open: "O", close: "W", save: "S", undo: "Z", redo: "Shift+Z", cut: "X", copy: "C", paste: "V", "select-all": "A" };
  const keys = { n: "new", o: "open", w: "close", s: "save" };
  const editName = { "select-all": "selectAll", clear: "delete" };
  const commandKey = navigator.platform.startsWith("Mac") ? "⌘" : "Ctrl+";
  const workspace = window.menuWorkspace;
  let catalog;
  let opened;
  let focusBeforeMenu;

  function node(tag, text, className) {
    const element = document.createElement(tag);
    if (text) element.textContent = text;
    if (className) element.className = className;
    return element;
  }

  function contextAllows(context, state) {
    if (!context) return true;
    if (context === "project") return state.project && !state.designer;
    return state[context] === true;
  }

  function editable(target) {
    return target?.matches("textarea:not([readonly]):not([disabled]), input:not([readonly]):not([disabled]):not([type=button]), [contenteditable=true]");
  }

  function enabled(action, state, target) {
    if (editor.has(action)) {
      const selection = (typeof target?.selectionStart === "number" && target.selectionStart !== target.selectionEnd)
        || Boolean(document.getSelection()?.toString());
      if (action === "copy") return selection;
      if (action === "select-all") return editable(target) || target?.matches("pre");
      if (action === "cut" || action === "clear") return editable(target) && selection;
      return editable(target);
    }
    switch (action) {
      case "new": return state.canCreate && !state.designer;
      case "open": return state.canOpen;
      case "close": return state.active;
      case "close-all": return state.active && !state.busy;
      case "save": case "revert": return state.designer && state.dirty;
      case "exit": return state.desktop;
      case "do": return state.project && state.hasPrograms && !state.designer;
      case "project": return !state.designer;
      case "project-add":
      case "project-plan": return state.project && !state.designer;
      case "project-remove": return state.project && state.hasMember && !state.designer;
      case "project-main": return state.project && state.canSetMain && !state.designer;
      case "project-include": return state.project && state.memberExcluded && !state.designer;
      case "project-exclude": return state.project && state.canExclude && !state.designer;
      case "modify": return state.modifiable && !state.designer;
      case "run-project": return state.runnableProject && !state.designer;
      case "run": return state.runnable && !state.designer;
      case "run-form": return state.runnable && state.designer && !state.dirty;
      case "browse": return state.table && !state.designer;
      case "properties": return state.designer;
      case "help": case "coverage": case "about": case "command": case "toolbars": return true;
      default: return false;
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
      if (action === "select-all" && target?.matches("pre")) {
        const range = document.createRange();
        range.selectNodeContents(target);
        window.getSelection().removeAllRanges();
        window.getSelection().addRange(range);
      } else if (native?.editCommand) {
        native.editCommand.postMessage(action);
      } else {
        document.execCommand(editName[action] ?? action);
      }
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
    const state = workspace.state();
    for (const group of groups) group.element.hidden = !contextAllows(group.source.context, state);
    for (const button of toolbarButtons) {
      button.disabled = !enabled(button.dataset.toolbarAction, state);
    }
  }

  for (const button of toolbarButtons) {
    button.addEventListener("click", () => dispatch(button.dataset.toolbarAction));
  }

  function openMenu(group, position = 0) {
    if (!opened) {
      const active = document.activeElement;
      if (!bar.contains(active)) focusBeforeMenu = active;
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
      const button = node("button", entry.title ?? entry.label, "menu-item");
      button.type = "button";
      button.tabIndex = -1;
      button.setAttribute("role", "menuitem");
      const available = enabled(entry.action, state, focusBeforeMenu);
      button.setAttribute("aria-disabled", String(!available));
      if (entry.note) button.title = entry.note;
      if (shortcut[entry.action]) button.append(node("span", commandKey + shortcut[entry.action], "menu-key"));
      if (entry.action === "command") button.append(node("span", "Ctrl+F2", "menu-key"));
      button.addEventListener("click", () => {
        if (!available) return;
        const target = focusBeforeMenu;
        closeMenu();
        dispatch(entry.action, target);
      });
      items.push(button);
    }
    group.panel.replaceChildren(...items);
    group.heading.setAttribute("aria-expanded", "true");
    group.panel.hidden = false;
    group.panel.style.left = "";
    const overflow = group.panel.getBoundingClientRect().right - window.innerWidth + 6;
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
      panel.id = `workspace-menu-${source.label.toLowerCase()}`;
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
    const action = event.ctrlKey && event.key === "F2" ? "command"
      : (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey ? keys[event.key.toLowerCase()] : null;
    if (!action || document.querySelector(".workspace-dialog[open]")) return;
    const target = document.activeElement;
    if (!enabled(action, workspace.state(), target)) return;
    event.preventDefault();
    closeMenu();
    dispatch(action, target);
  });
  window.refreshWorkspaceMenus = refreshGroups;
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
