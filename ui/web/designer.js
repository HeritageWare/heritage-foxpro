(() => {
  "use strict";

  const dialog = document.getElementById("form-designer");
  const title = document.getElementById("designer-title");
  const surface = document.getElementById("designer-surface");
  const options = document.getElementById("designer-object");
  const propertiesPane = document.getElementById("designer-properties");
  const propertiesTitle = document.getElementById("properties-title");
  const propertyViews = document.querySelectorAll("[data-property-view]");
  const propertyFilter = document.getElementById("property-filter");
  const propertyFilterEmpty = document.getElementById("property-filter-empty");
  const fields = document.getElementById("designer-fields");
  const fixedRows = Array.from(fields.querySelectorAll("label[data-property]"));
  const dataEnvironmentWindow = document.getElementById("data-environment-window");
  const dataEnvironmentTitle = document.getElementById("data-environment-title");
  const dataEnvironmentEmpty = document.getElementById("data-environment-empty");
  const cursorAddForm = document.getElementById("data-environment-add-form");
  const cursorList = document.getElementById("data-environment-cursors");
  const closeButton = document.getElementById("designer-close");
  const editValue = document.getElementById("property-value");
  const acceptEdit = document.getElementById("property-accept");
  const cancelEdit = document.getElementById("property-cancel");
  const description = document.getElementById("property-description");
  const status = document.getElementById("designer-status");
  const methodList = document.getElementById("designer-methods");
  const controlTools = Array.from(document.querySelectorAll("#form-controls [data-control-tool]"));
  const tabOrderDialog = document.getElementById("tab-order");
  const tabOrderList = document.getElementById("tab-order-list");
  const tabOrderStatus = document.getElementById("tab-order-status");
  const geometry = ["left", "top", "width", "height"];
  const resizeCursors = {
    nw: "nwse-resize", n: "ns-resize", ne: "nesw-resize", e: "ew-resize",
    se: "nwse-resize", s: "ns-resize", sw: "nesw-resize", w: "ew-resize",
  };
  const captionClasses = new Set(["form", "label", "commandbutton", "checkbox", "optionbutton", "page", "header"]);
  const controlSourceClasses = new Set(["checkbox", "combobox", "editbox", "listbox", "optiongroup", "spinner", "textbox"]);
  const listClasses = new Set(["combobox", "listbox"]);
  const numericProps = new Set([
    "left", "top", "width", "height", "tabindex", "anchor", "alignment", "fontsize",
    "rowsourcetype", "style", "borderstyle", "backstyle", "maxlength", "scrollbars",
    "columncount", "pagecount", "interval", "windowtype", "scalemode",
  ]);
  const windows = () => window.workspaceWindows;
  // VFP 9 Properties window event and method slots per base class; stored code adds custom methods.
  const inputSlots = ["Click", "DblClick", "Destroy", "Error", "GotFocus", "Init", "InteractiveChange", "KeyPress",
    "LostFocus", "ProgrammaticChange", "Refresh", "SetFocus", "Valid", "When"];
  const methodSlots = {
    form: ["Activate", "Click", "DblClick", "Deactivate", "Destroy", "Error", "Init", "InteractiveChange", "Load",
      "QueryUnload", "Refresh", "Release", "Unload"],
    label: ["Click", "DblClick", "Destroy", "Error", "Init", "Refresh", "RightClick"],
    commandbutton: ["Click", "Destroy", "Error", "GotFocus", "Init", "LostFocus", "Refresh", "SetFocus", "Valid", "When"],
    checkbox: inputSlots, combobox: inputSlots, editbox: inputSlots, listbox: inputSlots, optiongroup: inputSlots,
    spinner: inputSlots, textbox: inputSlots,
  };
  const defaultSlots = ["Click", "DblClick", "Destroy", "Error", "Init", "Refresh"];
  const methodKinds = new Set(["REFRESH", "RELEASE", "SETFOCUS"]);
  const methodHelp = {
    ACTIVATE: "Occurs when a form becomes active.",
    CLICK: "Occurs when the user presses and releases the left mouse button over the object.",
    DBLCLICK: "Occurs when the user double-clicks the object.",
    DEACTIVATE: "Occurs when a form is no longer active.",
    DESTROY: "Occurs when an object is released.",
    ERROR: "Occurs when an error happens in a method at run time.",
    GOTFOCUS: "Occurs when an object receives the focus.",
    INIT: "Occurs when an object is created.",
    INTERACTIVECHANGE: "Occurs when the user changes the value of a control with the keyboard or the mouse.",
    KEYPRESS: "Occurs when the user presses and releases a key.",
    LOAD: "Occurs just before an object is created.",
    LOSTFOCUS: "Occurs when an object loses the focus.",
    PROGRAMMATICCHANGE: "Occurs when the value of a control is changed in code.",
    QUERYUNLOAD: "Occurs before a form is unloaded.",
    REFRESH: "Repaints a form or control and refreshes any values.",
    RELEASE: "Releases a form from memory.",
    RIGHTCLICK: "Occurs when the user presses and releases the right mouse button over the object.",
    SETFOCUS: "Gives the focus to a control.",
    UNLOAD: "Occurs after an object is released.",
    VALID: "Occurs before a control loses the focus.",
    WHEN: "Occurs before a control receives the focus.",
  };
  let state;
  let opening = false;
  let rows = fixedRows;
  let current = rows.find((row) => row.dataset.property === "caption");
  let view = "all";

  async function request(path, body) {
    const response = await fetch(path, {
      method: "POST",
      headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
      body,
    });
    if (!response.ok) throw new Error((await response.text()).trim());
    return response.json();
  }

  function note(text, error = false) {
    status.textContent = text;
    status.classList.toggle("error", error);
  }

  function announce() {
    document.dispatchEvent(new CustomEvent("heritage-document-change", { detail: { source: "designer" } }));
    window.refreshWorkspaceMenus?.();
  }

  function inputOf(row) {
    return row.querySelector("input");
  }

  function describe(row) {
    const [name, help] = description.children;
    name.textContent = row ? row.querySelector(".prop-name").textContent : "";
    help.textContent = row?.dataset.help ?? "";
  }

  function setCurrent(row) {
    if (!row || row.hidden) row = rows.find((item) => !item.hidden);
    current = row;
    for (const item of rows) item.classList.toggle("is-current", item === row);
    editValue.value = row ? inputOf(row).value : "";
    describe(row);
    syncEditBar();
  }

  function markSet() {
    for (const row of rows) row.classList.toggle("is-set", inputOf(row).value !== "");
  }

  function filterProperties() {
    const query = propertyFilter.value.trim().toLowerCase();
    for (const row of rows) {
      const hiddenByTab =
        (view === "layout" && !row.hasAttribute("data-layout")) ||
        (view === "data" && !row.hasAttribute("data-data")) ||
        (view === "other" && !row.hasAttribute("data-other")) ||
        (view === "favorites" && !row.hasAttribute("data-favorite"));
      row.hidden = row.hasAttribute("data-unavailable") || hiddenByTab || !row.dataset.property.includes(query);
    }
    propertyFilterEmpty.hidden = rows.some((row) => !row.hidden);
    setCurrent(current);
  }

  function showProperties(next) {
    view = next;
    for (const button of propertyViews) {
      const on = button.dataset.propertyView === view;
      button.setAttribute("aria-selected", String(on));
      button.tabIndex = on ? 0 : -1;
    }
    propertyFilter.hidden = view === "methods";
    fields.hidden = view === "methods";
    methodList.hidden = view !== "methods";
    if (view === "methods") renderMethods();
    else filterProperties();
    syncEditBar();
  }

  propertyFilter.addEventListener("input", filterProperties);
  for (const button of propertyViews) {
    button.addEventListener("click", () => showProperties(button.dataset.propertyView));
  }

  // Methods tab -------------------------------------------------------------------
  function svgIcon(name) {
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

  function methodRows(object) {
    if (!object) return [];
    const slots = methodSlots[object.class.toLowerCase()] ?? defaultSlots;
    const stored = new Map((object.methods ?? []).map((name) => [name.toUpperCase(), name]));
    const names = new Map(slots.map((name) => [name.toUpperCase(), name]));
    for (const [key, name] of stored) names.set(key, name);
    return [...names].map(([key, name]) => ({
      name, stored: stored.has(key), custom: !slots.some((slot) => slot.toUpperCase() === key),
    })).sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: "base" }));
  }

  function methodOptions() {
    return Array.from(methodList.querySelectorAll("[role='option']"));
  }

  function describeMethod(row) {
    const [name, help] = description.children;
    name.textContent = row?.name ?? "";
    help.textContent = !row ? "" : row.custom ? "User-defined method." : methodHelp[row.name.toUpperCase()] ?? "";
  }

  function renderMethods() {
    if (!state?.selected) {
      methodList.replaceChildren();
      describeMethod(null);
      return;
    }
    const list = methodRows(state.selected);
    if (!list.some((row) => row.name.toUpperCase() === state.method?.toUpperCase())) {
      state.method = (list.find((row) => row.stored) ?? list.find((row) => row.name === "Init") ?? list[0])?.name;
    }
    methodList.replaceChildren(...list.map((row, index) => {
      const option = document.createElement("div");
      option.id = `designer-method-${index}`;
      option.setAttribute("role", "option");
      option.dataset.method = row.name;
      option.classList.toggle("is-user", row.stored);
      option.title = row.stored ? `${row.name}: [User Procedure]` : row.name;
      const name = document.createElement("span");
      name.className = "prop-name";
      name.append(svgIcon(row.custom || methodKinds.has(row.name.toUpperCase()) ? "method-box" : "event-bolt"), row.name);
      const value = document.createElement("span");
      value.className = "prop-value";
      value.textContent = row.stored ? "[User Procedure]" : "[Default]";
      option.append(name, value);
      return option;
    }));
    setMethod(state.method, false);
  }

  function setMethod(name, scroll = true) {
    if (!state) return;
    const options = methodOptions();
    const option = options.find((item) => item.dataset.method.toUpperCase() === name?.toUpperCase()) ?? options[0];
    state.method = option?.dataset.method;
    for (const item of options) item.setAttribute("aria-selected", String(item === option));
    if (option) methodList.setAttribute("aria-activedescendant", option.id);
    else methodList.removeAttribute("aria-activedescendant");
    if (scroll) option?.scrollIntoView({ block: "nearest" });
    const row = methodRows(state.selected).find((item) => item.name === state.method);
    describeMethod(row);
    if (view === "methods") editValue.value = row ? (row.stored ? "[User Procedure]" : "[Default]") : "";
  }

  function defaultMethod(object) {
    const list = methodRows(object);
    const stored = list.find((row) => row.stored);
    if (stored) return stored.name;
    const preferred = object === state.objects[0] ? "Init" : "Click";
    return (list.find((row) => row.name === preferred) ?? list.find((row) => row.name === "Init") ?? list[0])?.name;
  }

  async function openMethod(name, object = state?.selected) {
    if (!state || !object || !name || state.busy) return;
    const owner = state;
    const formName = owner.member.name.split(/[\\/]/).at(-1).replace(/\.[^.]*$/, "");
    await window.codeEditor.openMethod(
      () => request("/api/designer/method/open", `${owner.id}\n${object.row}\n${name}`),
      {
        key: { designer: owner.id, row: object.row, name },
        formName, project: owner.project, member: owner.member, objects: owner.objects, notify: owner.notify,
        onSaved(result) {
          const target = owner.objects.find((item) => item.row === result.row);
          if (target) target.methods = result.methods;
          if (state !== owner) return;
          announce();
          if (view === "methods" && state.selected === target) renderMethods();
          note(`${result.object}.${result.method} saved.`);
        },
      },
    );
  }

  function codeWindow() {
    if (!state || state.busy) return;
    const object = state.selected ?? state.objects[0];
    const list = methodRows(object);
    const chosen = view === "methods" && list.some((row) => row.name === state.method) ? state.method : defaultMethod(object);
    openMethod(chosen, object);
  }

  methodList.addEventListener("click", (event) => {
    const option = event.target.closest("[role='option']");
    if (option) setMethod(option.dataset.method);
  });
  methodList.addEventListener("dblclick", (event) => {
    const option = event.target.closest("[role='option']");
    if (option) openMethod(option.dataset.method);
  });
  methodList.addEventListener("keydown", (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const options = methodOptions();
    const index = options.findIndex((item) => item.getAttribute("aria-selected") === "true");
    const step = { ArrowDown: 1, ArrowUp: -1, PageDown: 8, PageUp: -8 }[event.key];
    let next = null;
    if (step) next = Math.max(0, Math.min(options.length - 1, index + step));
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = options.length - 1;
    else if (event.key === "Enter") {
      event.preventDefault();
      if (state?.method) openMethod(state.method);
      return;
    } else return;
    event.preventDefault();
    if (options[next]) setMethod(options[next].dataset.method);
  });

  function syncEditBar() {
    editValue.disabled = view === "methods" || !current || inputOf(current).disabled || inputOf(current).readOnly;
    acceptEdit.disabled = cancelEdit.disabled = editValue.disabled;
  }

  function sync() {
    const busy = Boolean(state?.busy);
    closeButton.disabled = busy;
    options.disabled = busy;
    for (const input of fields.querySelectorAll("input")) {
      input.disabled = busy || (input.name === "caption" && !captionClasses.has(state?.selected?.class.toLowerCase()));
    }
    syncEditBar();
    markSet();
    for (const button of controlTools) button.disabled = !state || busy;
    for (const element of cursorAddForm?.elements ?? []) element.disabled = busy;
    for (const button of cursorList.querySelectorAll("button")) button.disabled = busy;
    state?.notify();
    announce();
  }

  function literal(value) {
    const end = { '"': '"', "'": "'", "[": "]" }[value[0]];
    return end && value.endsWith(end) ? value.slice(1, -1) : value;
  }

  function valueFor(object, key) {
    const edit = state.changes.get(object.row)?.get(key);
    if (edit !== undefined) return edit;
    if (key === "tabindex" && object.tabIndex != null) return String(object.tabIndex);
    const stored = object.properties[key];
    if (stored === undefined || stored === "") return "";
    if (numericProps.has(key)) {
      const value = String(stored).trim();
      return /^-?\d+(\.0+)?$/.test(value) ? String(Number(value)) : "";
    }
    return literal(String(stored));
  }

  function showStoredProperties(object) {
    const stored = new Map(Object.entries(object.properties ?? {}).map(([name, value]) => [name.toLowerCase(), { name, value }]));
    if (object.tabIndex != null) stored.set("tabindex", { name: "TabIndex", value: object.tabIndex });
    const cls = object.class.toLowerCase();
    const isForm = object === state.objects[0];
    const inapplicable = (key, row) => {
      if (row.hasAttribute("data-form-only") && !isForm) return true;
      if (key === "anchor" || key === "tabindex") return isForm;
      if (key === "caption") return !captionClasses.has(cls);
      if (key === "controlsource" || key === "inputmask" || key === "format" || key === "value") {
        return !controlSourceClasses.has(cls);
      }
      if (key === "maxlength" || key === "readonly") return !["textbox", "editbox", "spinner", "combobox"].includes(cls);
      if (key === "recordsource") return cls !== "grid";
      if (key === "rowsource" || key === "rowsourcetype") return !listClasses.has(cls);
      if (key === "default" || key === "cancel") return cls !== "commandbutton";
      return false;
    };
    const currentKey = current?.dataset.property;
    for (const row of rows) if (!fixedRows.includes(row)) row.remove();
    for (const row of fixedRows) {
      const key = row.dataset.property;
      const input = inputOf(row);
      const hiddenForClass = inapplicable(key, row);
      input.value = hiddenForClass ? "" : valueFor(object, key);
      row.toggleAttribute("data-unavailable", hiddenForClass);
      stored.delete(key);
    }
    rows = [...fixedRows];
    for (const [key, { name, value }] of stored) {
      if (value === "" || value == null) continue;
      const row = document.createElement("label");
      row.dataset.property = key;
      row.toggleAttribute("data-layout", key === "tabindex");
      row.toggleAttribute("data-other", key !== "tabindex");
      const label = document.createElement("span");
      label.className = "prop-name";
      label.append(svgIcon("prop-item"), name.charAt(0).toUpperCase() + name.slice(1));
      const input = document.createElement("input");
      input.type = "text";
      input.readOnly = true;
      input.value = literal(String(value ?? ""));
      row.append(label, input);
      rows.push(row);
      propertyFilterEmpty.before(row);
    }
    current = rows.find((row) => row.dataset.property === currentKey);
  }

  function nodes(object) {
    if (!state.page) return [];
    if (object === state.objects[0]) return Array.from(state.page.querySelectorAll("main > .titlebar"));
    return Array.from(state.page.querySelectorAll("[data-vfp-name]")).filter(
      (node) => node.dataset.vfpName.toLowerCase() === object.name.toLowerCase(),
    );
  }

  function previewColor(value) {
    if (!/^\s*\d+\s*,\s*\d+\s*,\s*\d+\s*$/.test(value)) return "";
    const rgb = value.split(",").map(Number);
    return rgb.every((component) => component <= 255) ? `rgb(${rgb.join(", ")})` : "";
  }

  function repaint() {
    if (!state.page) return;
    const client = state.page.querySelector(".client");
    for (const object of state.objects) {
      const isForm = object === state.objects[0];
      for (const node of nodes(object)) {
        const style = (isForm ? client : node).style;
        for (const [key, value] of state.changes.get(object.row) ?? []) {
          if (geometry.includes(key) && /^-?\d+$/.test(value)) {
            if (!isForm || key === "width" || key === "height") {
              style[key] = `${value}px`;
            }
            if (isForm && key === "width") node.parentElement.style.width = `${value}px`;
          } else if (key === "caption") {
            const caption = value.replaceAll("\\<", "");
            if (node.classList.contains("checkbox")) {
              node.querySelector("span")?.replaceChildren(document.createTextNode(caption));
            } else {
              (node.querySelector(".form-title-caption") ?? node).textContent = caption;
            }
          } else if (key === "backcolor" || key === "forecolor") {
            const color = previewColor(value);
            if (color) style[key === "backcolor" ? "backgroundColor" : "color"] = color;
          } else if (key === "fontbold") {
            if (/^(\.T\.|T|TRUE|1)$/i.test(value.trim())) style.fontWeight = "bold";
            else if (/^(\.F\.|F|FALSE|0)$/i.test(value.trim())) style.fontWeight = "normal";
          } else if (key === "fontname" && value.trim()) {
            style.fontFamily = `${JSON.stringify(value.trim())}, "MS Sans Serif", Tahoma, Arial, sans-serif`;
          } else if (key === "fontsize" && /^\d+$/.test(value.trim())) {
            const size = Number(value);
            if (size > 0 && size <= 512) style.fontSize = `${size}pt`;
          } else if (key === "visible") {
            const visibility = isForm ? node.parentElement.style : style;
            if (/^(\.F\.|F|FALSE|0)$/i.test(value.trim())) visibility.opacity = "0.55";
            else if (/^(\.T\.|T|TRUE|1)$/i.test(value.trim())) visibility.opacity = "";
          }
        }
        const marked = state.selection.has(object);
        node.style.outline = marked ? `1px ${object === state.selected ? "dashed" : "dotted"} #000` : "";
        node.style.outlineOffset = "-1px";
      }
    }
    if (!state.handles) return;
    const [node] = nodes(state.selected);
    const canResize = node && state.selected !== state.objects[0] && state.selection.size === 1
      && node.offsetWidth > 0 && node.offsetHeight > 0
      && node.offsetLeft < client.clientWidth && node.offsetLeft + node.offsetWidth > 0
      && node.offsetTop < client.clientHeight && node.offsetTop + node.offsetHeight > 0;
    for (const [direction, handle] of state.handles) {
      handle.hidden = !canResize;
      if (!canResize) continue;
      const horizontal = direction.includes("w") ? 0 : direction.includes("e") ? 1 : 0.5;
      const vertical = direction.includes("n") ? 0 : direction.includes("s") ? 1 : 0.5;
      const left = node.offsetLeft + Math.round(horizontal * node.offsetWidth) - 3;
      const top = node.offsetTop + Math.round(vertical * node.offsetHeight) - 3;
      handle.style.left = `${Math.max(0, Math.min(client.clientWidth - 6, left))}px`;
      handle.style.top = `${Math.max(0, Math.min(client.clientHeight - 6, top))}px`;
    }
  }

  // Shift+Click extends the selection with child controls; the form itself is always selected alone.
  function select(object, extend = false) {
    if (!object || state.busy) return;
    const form = state.objects[0];
    if (extend) {
      if (object === form) return;
      const children = [...state.selection].filter((item) => item !== form);
      if (!children.includes(object)) state.selection = new Set([...children, object]);
      else if (children.length > 1) {
        state.selection.delete(object);
        object = children.filter((item) => item !== object).at(-1);
      }
    } else {
      state.selection = new Set([object]);
    }
    state.selected = object;
    refreshSelection();
  }

  function refreshSelection() {
    const object = state.selected;
    options.value = object.row;
    showStoredProperties(object);
    markSet();
    if (view === "methods") renderMethods();
    else filterProperties();
    repaint();
    announce();
  }

  function selectedControls() {
    if (!state) return [];
    return [...state.selection].filter((object) => object !== state.objects[0]);
  }

  function fillOptions() {
    options.replaceChildren(...state.objects.map(
      (object) => new Option(`${object.name} (${object.class})`, object.row),
    ));
  }

  // Adopt a fresh designer snapshot after a layout edit, carrying pending property edits by object identity.
  function adopt(result) {
    const identity = (object) => `${object.name}\t${object.class}`.toLowerCase();
    const pending = new Map();
    for (const [row, properties] of state.changes) {
      const object = state.objects.find((item) => item.row === row);
      if (object) pending.set(identity(object), properties);
    }
    const chosen = new Set([...state.selection].map(identity));
    state.objects = result.objects;
    if (result.cursors !== undefined) state.cursors = result.cursors;
    if (result.id !== undefined) state.id = result.id;
    state.changes = new Map();
    for (const object of state.objects) {
      const properties = pending.get(identity(object));
      if (properties) state.changes.set(object.row, properties);
    }
    if (dataEnvironmentWindow.open) renderDataEnvironment();
    fillOptions();
    return state.objects.filter((object) => chosen.has(identity(object)));
  }

  function change(object, key, value) {
    const changes = state.changes.get(object.row) ?? new Map();
    changes.set(key, value);
    state.changes.set(object.row, changes);
  }

  function addCaptionButtons(page) {
    const bar = page.querySelector("main > .titlebar");
    if (!bar) return;
    const caption = page.createElement("span");
    caption.className = "form-title-caption";
    caption.replaceChildren(...bar.childNodes);
    Object.assign(caption.style, { flex: "1", minWidth: "0", overflow: "hidden", textOverflow: "ellipsis" });
    const buttons = page.createElement("span");
    buttons.className = "form-win-buttons";
    buttons.setAttribute("aria-hidden", "true");
    Object.assign(buttons.style, { display: "flex", flex: "none", gap: "2px", pointerEvents: "none" });
    for (const glyph of ["—", "□", "×"]) {
      const button = page.createElement("span");
      button.textContent = glyph;
      Object.assign(button.style, {
        boxSizing: "border-box", display: "grid", placeItems: "center", width: "18px", height: "16px",
        border: "1px solid", borderColor: "#fff #454545 #454545 #fff",
        background: "#d4d0c8", color: "#161616", font: "bold 12px/1 Arial, sans-serif",
      });
      buttons.append(button);
    }
    Object.assign(bar.style, { display: "flex", alignItems: "center", gap: "6px", padding: "2px 3px 2px 6px" });
    bar.append(caption, buttons);
  }

  function preview() {
    state.page = null;
    const owner = state;
    const frame = document.createElement("iframe");
    const hitArea = document.createElement("div");
    hitArea.className = "designer-hit-area";
    hitArea.setAttribute("aria-hidden", "true");
    hitArea.addEventListener("pointerdown", (event) => startDrag(event, frame, hitArea));
    hitArea.addEventListener("pointermove", (event) => {
      if (hitArea.hasPointerCapture(event.pointerId)) return;
      const rect = frame.getBoundingClientRect();
      const target = state?.page?.elementFromPoint(event.clientX - rect.left, event.clientY - rect.top);
      hitArea.style.cursor = !state?.tool && resizeCursors[target?.dataset.resizeHandle] || "";
    });
    // Double-clicking an object opens its Code window, like the VFP 9 Form Designer.
    hitArea.addEventListener("dblclick", (event) => {
      if (event.button === 0) codeWindow();
    });
    hitArea.addEventListener("wheel", (event) => {
      if (!state?.page) return;
      event.preventDefault();
      state.page.defaultView?.scrollBy(event.deltaX, event.deltaY);
    }, { passive: false });
    frame.title = "Form Designer canvas";
    frame.setAttribute("sandbox", "allow-same-origin");
    frame.addEventListener("load", () => {
      if (state !== owner || !frame.isConnected) return;
      const page = frame.contentDocument;
      if (!page || page.URL === "about:blank") return;
      if (page.contentType !== "text/html") {
        note(page.body?.textContent.trim() || "Form canvas unavailable.", true);
        return;
      }
      const client = page.querySelector(".client");
      if (!client) {
        note("Form canvas unavailable.", true);
        return;
      }
      state.page = page;
      page.body.style.userSelect = "none";
      addCaptionButtons(page);
      state.handles = new Map(Object.entries(resizeCursors).map(([direction, cursor]) => {
        const handle = page.createElement("div");
        handle.className = "designer-resize-handle";
        handle.dataset.resizeHandle = direction;
        handle.setAttribute("aria-hidden", "true");
        Object.assign(handle.style, {
          position: "absolute", width: "6px", height: "6px", background: "#000",
          border: "0", cursor, zIndex: "100", touchAction: "none",
        });
        return [direction, handle];
      }));
      state.handle = state.handles.get("se");
      client.style.backgroundImage = "radial-gradient(circle, #000000 0.5px, transparent 0.75px)";
      client.style.backgroundSize = "8px 8px";
      client.append(...state.handles.values());
      repaint();
    });
    frame.src = `/preview?${state.query}`;
    surface.replaceChildren(frame, hitArea);
  }

  function startDrag(event, frame, hitArea) {
    if (event.button !== 0 || state.busy || !state.page) return;
    if (!dialog.contains(document.activeElement)) title.focus({ preventScroll: true });
    const rect = frame.getBoundingClientRect();
    if (state.tool) {
      event.preventDefault();
      const client = state.page.querySelector(".client")?.getBoundingClientRect() ?? { left: 0, top: 0 };
      const left = Math.max(0, Math.round(event.clientX - rect.left - client.left));
      const top = Math.max(0, Math.round(event.clientY - rect.top - client.top));
      addControl(state.tool, left, top);
      return;
    }
    const target = state.page.elementFromPoint(event.clientX - rect.left, event.clientY - rect.top);
    const resizing = target === state.handle ? "se" : target?.dataset.resizeHandle;
    const node = resizing ? nodes(state.selected)[0] : target?.closest("[data-vfp-name]");
    const object = resizing ? state.selected
      : node ? state.objects.find((item) => nodes(item).includes(node)) : state.objects[0];
    if (!object) return;
    event.preventDefault();
    if (event.shiftKey && !resizing) {
      select(object, true);
      return;
    }
    select(object);
    if (!node) return;

    const startX = event.clientX;
    const startY = event.clientY;
    const left = parseInt(node.style.left, 10) || 0;
    const top = parseInt(node.style.top, 10) || 0;
    const width = node.offsetWidth;
    const height = node.offsetHeight;
    hitArea.setPointerCapture(event.pointerId);
    const stop = () => {
      hitArea.removeEventListener("pointermove", move);
      hitArea.removeEventListener("lostpointercapture", stop);
    };
    let moved = false;
    const move = (pointer) => {
      const dx = Math.round(pointer.clientX - startX);
      const dy = Math.round(pointer.clientY - startY);
      if (!dx && !dy && !moved) return;
      moved = true;
      const limit = (value, min) => Math.max(min, Math.min(16384, value));
      if (resizing) {
        const resize = (edge, position, size, delta, positionKey, sizeKey) => {
          if (resizing.includes(edge)) {
            const end = position + size;
            const minimum = Math.max(-16384, end - 16384);
            const next = Math.max(minimum, Math.min(end - 1, limit(position + delta, -16384)));
            change(object, positionKey, String(next));
            change(object, sizeKey, String(end - next));
          } else {
            change(object, sizeKey, String(limit(size + delta, 1)));
          }
        };
        if (/[ew]/.test(resizing)) resize("w", left, width, dx, "left", "width");
        if (/[ns]/.test(resizing)) resize("n", top, height, dy, "top", "height");
      } else {
        change(object, "left", String(limit(left + dx, -16384)));
        change(object, "top", String(limit(top + dy, -16384)));
      }
      select(object);
      sync();
    };
    hitArea.addEventListener("pointermove", move);
    hitArea.addEventListener("lostpointercapture", stop);
  }

  function openProperties(focus) {
    windows().open(propertiesPane, false);
    if (focus) options.focus();
  }

  function boundCursors() {
    const cursors = new Map();
    const propertyText = (object, key) => literal(String(object.properties?.[key] ?? "").trim());
    function addCursor(alias, source = "") {
      if (!alias) return null;
      const key = alias.toLowerCase();
      if (!cursors.has(key)) cursors.set(key, { alias, source, fields: new Map() });
      const cursor = cursors.get(key);
      cursor.source ||= source;
      return cursor;
    }
    function addField(cursor, name) {
      if (cursor && name && !cursor.fields.has(name.toLowerCase())) cursor.fields.set(name.toLowerCase(), name);
    }

    for (const cursor of state.cursors ?? []) {
      const item = addCursor(cursor.alias, cursor.source);
      if (!item) continue;
      item.editable = true;
      for (const field of cursor.fields ?? []) addField(item, typeof field === "string" ? field : field.name);
    }
    for (const object of state.objects) {
      const binding = /^([a-z_]\w*)\s*(?:\.|->)\s*([a-z_]\w*)$/i.exec(propertyText(object, "controlsource"));
      if (binding) {
        const cursor = state.cursors == null ? addCursor(binding[1]) : cursors.get(binding[1].toLowerCase());
        addField(cursor, binding[2]);
      }
    }
    return [...cursors.values()];
  }

  function renderDataEnvironment() {
    const cursors = boundCursors();
    cursorList.replaceChildren(...cursors.map(({ alias, source, fields, editable }) => {
      const item = document.createElement("li");
      const heading = document.createElement("strong");
      heading.append(svgIcon("table-dbf"), alias);
      if (editable) {
        const remove = document.createElement("button");
        remove.type = "button";
        remove.className = "win-button de-remove-cursor";
        remove.textContent = "Remove";
        remove.setAttribute("aria-label", `Remove ${alias}`);
        remove.disabled = state.busy;
        remove.addEventListener("click", () => editDataEnvironment("remove", alias, `${alias} removed.`));
        heading.append(remove);
      }
      item.append(heading);
      if (source && source.toLowerCase() !== alias.toLowerCase()) {
        const filename = document.createElement("span");
        filename.className = "cursor-source";
        filename.textContent = source;
        item.append(filename);
      }
      if (fields.size) {
        const list = document.createElement("ul");
        list.setAttribute("role", "list");
        list.setAttribute("aria-label", `Fields in ${alias}`);
        for (const name of fields.values()) {
          const field = document.createElement("li");
          field.textContent = name;
          list.append(field);
        }
        item.append(list);
      } else {
        const empty = document.createElement("p");
        empty.className = "pane-empty";
        empty.textContent = "No field metadata available.";
        item.append(empty);
      }
      return item;
    }));
    dataEnvironmentEmpty.hidden = cursors.length > 0;
    cursorList.hidden = cursors.length === 0;
  }

  async function editDataEnvironment(action, body, message) {
    if (!state || state.busy) return false;
    const selected = state.selected;
    if (ownsMethod(window.codeEditor.method)) {
      window.codeEditor.close();
      if (window.codeEditor.active) return false;
    }
    const done = await edit(`/api/designer/data-environment/${action}`, body);
    if (!done) return false;
    state.selected = done.kept.find((object) => object.name === selected.name && object.class === selected.class)
      ?? state.objects[0];
    state.selection = new Set(done.kept.length ? done.kept : [state.selected]);
    refreshSelection();
    note(message);
    return true;
  }

  cursorAddForm?.addEventListener("submit", async (event) => {
    event.preventDefault();
    const tablePath = cursorAddForm.querySelector("#data-environment-table-path, [name='tablePath']")?.value.trim();
    const alias = cursorAddForm.querySelector("#data-environment-alias, [name='alias']")?.value.trim()
      || tablePath?.split(/[\\/]/).at(-1).replace(/\.dbf$/i, "");
    if (!tablePath || !alias) return;
    if (await editDataEnvironment("add", `${tablePath}\n${alias}`, `${alias} added.`)) cursorAddForm.reset();
  });

  function openDataEnvironment() {
    if (!dialog.open || !state) return;
    dataEnvironmentTitle.textContent = `Data Environment - ${state.member.name}`;
    renderDataEnvironment();
    windows().open(dataEnvironmentWindow);
  }

  function closeDataEnvironment() {
    dataEnvironmentWindow.close();
    if (dialog.open) {
      windows().activate(dialog);
      title.focus({ preventScroll: true });
    }
  }

  async function show(project, member, notify, refresh) {
    if (opening || dialog.open) return;
    opening = true;
    try {
      const result = await request("/api/designer/open", `${project}:${member.id}`);
      state = {
        ...result, notify, refresh, project, member,
        query: new URLSearchParams({ project, asset: member.id }),
        changes: new Map(), busy: false, selection: new Set(), tool: "",
      };
      title.textContent = `Form Designer - ${member.name}`;
      propertiesTitle.textContent = `Properties - ${member.name}`;
      fillOptions();
      setTool("");
      note("");
      if (!windows().propertiesHidden) openProperties(false);
      windows().open(dialog, false);
      title.focus({ preventScroll: true });
      propertyFilter.value = "";
      showProperties("all");
      select(state.objects[0]);
      preview();
      sync();
    } catch (error) {
      note(error.message, true);
    } finally {
      opening = false;
    }
  }

  async function save() {
    if (!state?.changes.size || state.busy) return;
    const lines = [state.id];
    for (const [row, properties] of state.changes) {
      for (const [key, value] of properties) {
        if (/[\r\n\t]/.test(value)) {
          note("Property values must occupy one line.", true);
          return;
        }
        lines.push(`${row}\t${key}\t${value}`);
      }
    }
    state.busy = true;
    sync();
    try {
      const result = await request("/api/designer/save", lines.join("\n"));
      const row = state.selected.row;
      state.objects = result.objects;
      if (result.cursors !== undefined) state.cursors = result.cursors;
      if (dataEnvironmentWindow.open) renderDataEnvironment();
      fillOptions();
      state.changes.clear();
      state.busy = false;
      select(state.objects.find((object) => object.row === row));
      preview();
      state.refresh();
      note("Form saved.");
    } catch (error) {
      note(error.message, true);
    } finally {
      state.busy = false;
      sync();
    }
  }

  function discard() {
    if (!state || state.busy) return;
    const selected = state.selected;
    state.changes.clear();
    select(selected);
    preview();
    note("Changes discarded.");
    sync();
  }

  // Class Designer sessions number their IDs independently; only Form Designer methods belong to this form.
  function ownsMethod(method) {
    return Boolean(state && method?.designer === state.id && method.endpoint === "/api/designer/method");
  }

  function close() {
    if (state?.busy) return;
    if (state && ownsMethod(window.codeEditor.method)) {
      window.codeEditor.close();
      if (window.codeEditor.active) return;
    }
    if (state?.changes.size && !window.confirm(`Discard changes to ${state.member.name}?`)) return;
    if (tabOrderDialog.open) tabOrderDialog.close();
    setTool("");
    dialog.close();
    propertiesPane.close();
    dataEnvironmentWindow.close();
    surface.replaceChildren();
    const notify = state?.notify;
    state = null;
    note("");
    notify?.();
    for (const button of controlTools) button.disabled = true;
    announce();
  }

  // Form Controls toolbar: a control tool arms placement; the next canvas click adds that control.
  const toolNames = Object.fromEntries(controlTools.map((button) => [button.dataset.controlTool, button.getAttribute("aria-label")]));

  function setTool(tool) {
    if (state) state.tool = tool;
    for (const button of controlTools) button.setAttribute("aria-pressed", String(button.dataset.controlTool === tool));
    surface.classList.toggle("is-placing", Boolean(tool));
    if (tool) note(`Click the form to place a ${toolNames[tool]}. Esc cancels.`);
  }

  async function edit(path, body, describe) {
    if (!state || state.busy) return null;
    const owner = state;
    state.busy = true;
    sync();
    try {
      const result = await request(path, `${owner.id}\n${body}`);
      if (state !== owner) return null;
      const kept = adopt(result);
      state.busy = false;
      return { result, kept };
    } catch (error) {
      if (state === owner) note(error.message, true);
      return null;
    } finally {
      if (state === owner) {
        state.busy = false;
        sync();
        if (describe) describe();
      }
    }
  }

  async function addControl(baseClass, left, top) {
    setTool("");
    const done = await edit("/api/designer/control/add", `${baseClass}\n${left}\n${top}`);
    if (!done) return;
    const added = state.objects.find((object) => object.row === done.result.selectedRow) ?? state.objects.at(-1);
    select(added);
    preview();
    sync();
    note(`${added.name} added.`);
  }

  async function deleteSelected() {
    if (!state || state.busy) return;
    const targets = selectedControls();
    if (!targets.length) return;
    const method = window.codeEditor.method;
    if (ownsMethod(method) && targets.some((object) => object.row === method.row)) {
      window.codeEditor.close();
      if (window.codeEditor.active) return;
    }
    const names = targets.map((object) => object.name);
    let deleted = 0;
    for (const target of targets) {
      const object = state.objects.find((item) => item.name === target.name && item.class === target.class);
      if (!object) continue;
      state.changes.delete(object.row);
      if (!await edit("/api/designer/control/delete", String(object.row))) break;
      deleted++;
    }
    if (!state || !deleted) return;
    select(state.objects[0]);
    preview();
    sync();
    note(deleted === 1 ? `${names[0]} deleted.` : `${deleted} controls deleted.`);
  }

  // Layout toolbar: one control aligns to the form; several align to their shared extreme edge.
  function box(object) {
    const [node] = nodes(object);
    const read = (key, fallback) => {
      const value = Number.parseInt(valueFor(object, key), 10);
      return Number.isFinite(value) ? value : fallback;
    };
    if (object === state.objects[0]) {
      const client = state.page?.querySelector(".client");
      return { left: 0, top: 0, width: read("width", client?.offsetWidth ?? 0), height: read("height", client?.offsetHeight ?? 0) };
    }
    return {
      left: read("left", node?.offsetLeft ?? 0), top: read("top", node?.offsetTop ?? 0),
      width: read("width", node?.offsetWidth ?? 0), height: read("height", node?.offsetHeight ?? 0),
    };
  }

  const layoutNames = {
    "align-left": "Align Left Sides", "align-right": "Align Right Sides", "align-top": "Align Top Edges",
    "align-bottom": "Align Bottom Edges", "center-horizontal": "Center Horizontally",
    "center-vertical": "Center Vertically", "same-width": "Same Width", "same-height": "Same Height",
  };

  function canLayout(action) {
    const count = selectedControls().length;
    return Boolean(state && !state.busy && layoutNames[action] && count >= (action.startsWith("same-") ? 2 : 1));
  }

  function layout(action) {
    if (!canLayout(action)) return;
    const targets = selectedControls();
    const boxes = new Map(targets.map((object) => [object, box(object)]));
    const all = [...boxes.values()];
    const frame = box(state.objects[0]);
    const single = targets.length === 1;
    const minLeft = Math.min(...all.map((item) => item.left));
    const minTop = Math.min(...all.map((item) => item.top));
    const maxRight = Math.max(...all.map((item) => item.left + item.width));
    const maxBottom = Math.max(...all.map((item) => item.top + item.height));
    const set = (object, key, value) => {
      if (Math.round(value) !== boxes.get(object)[key]) change(object, key, String(Math.round(value)));
    };
    for (const [object, item] of boxes) {
      switch (action) {
        case "align-left": set(object, "left", single ? 0 : minLeft); break;
        case "align-right": set(object, "left", (single ? frame.width : maxRight) - item.width); break;
        case "align-top": set(object, "top", single ? 0 : minTop); break;
        case "align-bottom": set(object, "top", (single ? frame.height : maxBottom) - item.height); break;
        case "center-horizontal": set(object, "left", item.left + Math.round((frame.width - (maxRight - minLeft)) / 2) - minLeft); break;
        case "center-vertical": set(object, "top", item.top + Math.round((frame.height - (maxBottom - minTop)) / 2) - minTop); break;
        case "same-width": set(object, "width", Math.max(...all.map((other) => other.width))); break;
        case "same-height": set(object, "height", Math.max(...all.map((other) => other.height))); break;
      }
    }
    refreshSelection();
    sync();
    note(`${layoutNames[action]} applied.`);
  }

  // View → Tab Order: VFP 9 "By List" ordering of the form's controls, persisted as TabIndex.
  function tabOrderRows() {
    return state.objects.slice(1).sort((a, b) =>
      ((a.tabIndex ?? Infinity) - (b.tabIndex ?? Infinity)) || a.row - b.row);
  }

  function numberTabOrder() {
    Array.from(tabOrderList.options).forEach((option, index) => {
      option.textContent = `${index + 1}   ${option.dataset.label}`;
    });
    syncTabOrderButtons();
  }

  function syncTabOrderButtons() {
    const index = tabOrderList.selectedIndex;
    document.getElementById("tab-order-up").disabled = index <= 0;
    document.getElementById("tab-order-down").disabled = index < 0 || index >= tabOrderList.options.length - 1;
  }

  function openTabOrder() {
    if (!state || state.busy || state.objects.length < 2) return;
    setTool("");
    tabOrderList.replaceChildren(...tabOrderRows().map((object) => {
      const option = new Option("", object.row);
      option.dataset.label = `${object.name} (${object.class})`;
      return option;
    }));
    const selected = selectedControls().at(-1);
    tabOrderList.value = String(selected?.row ?? tabOrderList.options[0]?.value ?? "");
    numberTabOrder();
    tabOrderStatus.textContent = "";
    tabOrderStatus.classList.remove("error");
    tabOrderDialog.showModal();
    tabOrderList.focus();
  }

  function moveTabOrder(step) {
    const index = tabOrderList.selectedIndex;
    const option = tabOrderList.options[index];
    const target = tabOrderList.options[index + step];
    if (!option || !target) return;
    if (step < 0) target.before(option);
    else target.after(option);
    tabOrderList.selectedIndex = index + step;
    numberTabOrder();
  }

  document.getElementById("tab-order-up").addEventListener("click", () => moveTabOrder(-1));
  document.getElementById("tab-order-down").addEventListener("click", () => moveTabOrder(1));
  tabOrderList.addEventListener("change", syncTabOrderButtons);
  tabOrderList.addEventListener("keydown", (event) => {
    if (!event.altKey || !["ArrowUp", "ArrowDown"].includes(event.key)) return;
    event.preventDefault();
    moveTabOrder(event.key === "ArrowUp" ? -1 : 1);
  });
  document.getElementById("tab-order-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!state || state.busy) return;
    const rows = Array.from(tabOrderList.options, (option) => option.value);
    const primary = state.selected;
    const done = await edit("/api/designer/tab-order", rows.join(","));
    if (!done) {
      tabOrderStatus.textContent = status.textContent;
      tabOrderStatus.classList.add("error");
      return;
    }
    tabOrderDialog.close();
    select(state.objects.find((object) => object.name === primary?.name && object.class === primary?.class) ?? state.objects[0]);
    preview();
    note("Tab order saved.");
  });

  for (const button of controlTools) {
    button.disabled = true;
    button.addEventListener("mousedown", (event) => event.preventDefault());
    button.addEventListener("click", () => {
      if (!state || state.busy) return;
      const tool = button.dataset.controlTool;
      setTool(tool && state.tool === tool ? "" : tool);
      if (!tool) note("");
    });
  }

  // Delete removes the selected controls while the Form Designer is the active window (not while typing).
  document.addEventListener("keydown", (event) => {
    if (!state || state.busy || event.defaultPrevented || event.isComposing) return;
    if (event.key === "Escape" && state.tool && !document.querySelector(".workspace-dialog[open]")) {
      event.preventDefault();
      setTool("");
      note("");
      return;
    }
    if (!["Delete", "Backspace"].includes(event.key) || event.ctrlKey || event.metaKey || event.altKey) return;
    if (windows().active !== dialog || document.querySelector(".workspace-dialog[open]")) return;
    if (event.target?.closest?.("input, textarea, select, [contenteditable='true']")) return;
    if (!selectedControls().length) return;
    event.preventDefault();
    deleteSelected();
  });

  function commitEdit() {
    if (!current || editValue.disabled) return;
    const input = inputOf(current);
    if (input.value === editValue.value) return;
    input.value = editValue.value;
    input.dispatchEvent(new Event("input", { bubbles: true }));
  }

  options.addEventListener("change", () => select(state.objects.find((object) => String(object.row) === options.value)));
  fields.addEventListener("input", (event) => {
    if (!state || state.busy || !event.target.name || event.target.readOnly) return;
    change(state.selected, event.target.name, event.target.value);
    const row = event.target.closest("label");
    if (row === current) editValue.value = event.target.value;
    repaint();
    sync();
  });
  fields.addEventListener("focusin", (event) => setCurrent(event.target.closest("label[data-property]")));
  fields.addEventListener("pointerdown", (event) => {
    const row = event.target.closest("label[data-property]");
    if (row) setCurrent(row);
  });
  editValue.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      commitEdit();
    } else if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setCurrent(current);
    }
  });
  acceptEdit.addEventListener("click", commitEdit);
  cancelEdit.addEventListener("click", () => setCurrent(current));
  closeButton.addEventListener("click", close);
  document.getElementById("data-environment-close").addEventListener("click", closeDataEnvironment);
  dataEnvironmentWindow.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    event.preventDefault();
    closeDataEnvironment();
  });
  document.getElementById("close-properties").addEventListener("click", () => {
    propertiesPane.close();
    windows().propertiesHidden = true;
    if (dialog.open) windows().activate(dialog);
  });
  dialog.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && state?.tool) {
      event.preventDefault();
      setTool("");
      note("");
    } else if (event.key === "Escape") {
      event.preventDefault();
      close();
    } else if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "s") {
      event.preventDefault();
      save();
    }
  });
  propertiesPane.addEventListener("keydown", (event) => {
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "s") {
      event.preventDefault();
      save();
    }
  });
  window.formDesigner = {
    show, save, close, discard, code: codeWindow, layout, canLayout, deleteSelected, tabOrder: openTabOrder,
    dataEnvironment: openDataEnvironment,
    // Event and method slots of a VFP base class, shared with the Class Designer.
    methodSlots(base) { return [...(methodSlots[String(base ?? "").toLowerCase()] ?? defaultSlots)]; },
    objects() {
      return state ? state.objects.map(({ row, name, class: base, methods }) => ({ row, name, class: base, methods: [...(methods ?? [])] })) : [];
    },
    selectRow(row) {
      const object = state?.objects.find((item) => item.row === row);
      if (!object || state.busy) return;
      windows().activate(dialog);
      select(object);
    },
    openMethodAt(row, name) {
      const object = state?.objects.find((item) => item.row === row);
      if (object && !state.busy) openMethod(name, object);
    },
    get selectionCount() { return selectedControls().length; },
    get controlCount() { return state ? state.objects.length - 1 : 0; },
    get busy() { return Boolean(state?.busy); },
    properties() {
      if (!dialog.open) return;
      windows().propertiesHidden = false;
      openProperties(true);
    },
    hideProperties() {
      propertiesPane.close();
      windows().propertiesHidden = true;
    },
    get open() { return dialog.open; },
    get dirty() { return Boolean(state?.changes.size); },
    get member() { return state?.member ?? null; },
    get project() { return state?.project ?? null; },
  };
})();
