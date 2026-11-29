(() => {
  "use strict";

  const dialog = document.getElementById("form-designer");
  const title = document.getElementById("designer-title");
  const surface = document.getElementById("designer-surface");
  const options = document.getElementById("designer-object");
  const propertiesPane = document.getElementById("designer-properties");
  const propertiesTitle = document.getElementById("properties-title");
  const propertyViews = document.querySelectorAll("[data-property-view]");
  const fields = document.getElementById("designer-fields");
  const rows = Array.from(fields.querySelectorAll("label[data-property]"));
  const captionRow = fields.querySelector('[name="caption"]').closest("label");
  const closeButton = document.getElementById("designer-close");
  const editValue = document.getElementById("property-value");
  const acceptEdit = document.getElementById("property-accept");
  const cancelEdit = document.getElementById("property-cancel");
  const description = document.getElementById("property-description");
  const status = document.getElementById("designer-status");
  const methodList = document.getElementById("designer-methods");
  const geometry = ["left", "top", "width", "height"];
  const captionClasses = new Set(["form", "label", "commandbutton", "checkbox"]);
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
  let current = rows[0];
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
    editValue.disabled = !row || inputOf(row).disabled;
    describe(row);
  }

  function markSet() {
    for (const row of rows) row.classList.toggle("is-set", inputOf(row).value !== "");
  }

  function showProperties(next) {
    view = next;
    for (const button of propertyViews) {
      const on = button.dataset.propertyView === view;
      button.setAttribute("aria-selected", String(on));
      button.tabIndex = on ? 0 : -1;
    }
    captionRow.hidden = view === "layout";
    fields.hidden = view === "methods";
    methodList.hidden = view !== "methods";
    if (view === "methods") renderMethods();
    else setCurrent(current);
    syncEditBar();
  }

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
    editValue.disabled = view === "methods" || !current || inputOf(current).disabled;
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
    state?.notify();
  }

  function literal(value) {
    const end = { '"': '"', "'": "'", "[": "]" }[value[0]];
    return end && value.endsWith(end) ? value.slice(1, -1) : value;
  }

  function valueFor(object, key) {
    const edit = state.changes.get(object.row)?.get(key);
    if (edit !== undefined) return edit;
    const stored = object.properties[key];
    if (stored === undefined) return "";
    if (key === "caption") return literal(stored);
    const value = stored.trim();
    return /^-?\d+(\.0+)?$/.test(value) ? String(Number(value)) : "";
  }

  function nodes(object) {
    if (!state.page) return [];
    if (object === state.objects[0]) return Array.from(state.page.querySelectorAll("main > .titlebar"));
    return Array.from(state.page.querySelectorAll("[data-vfp-name]")).filter(
      (node) => node.dataset.vfpName.toLowerCase() === object.name.toLowerCase(),
    );
  }

  function repaint() {
    if (!state.page) return;
    for (const object of state.objects) {
      for (const node of nodes(object)) {
        for (const [key, value] of state.changes.get(object.row) ?? []) {
          if (geometry.includes(key) && /^-?\d+$/.test(value)) {
            if (object !== state.objects[0]) node.style[key] = `${value}px`;
            else if (key === "width" || key === "height") {
              node.parentElement.querySelector(".client").style[key] = `${value}px`;
              if (key === "width") node.parentElement.style.width = `${value}px`;
            }
          } else if (key === "caption") {
            const caption = value.replaceAll("\\<", "");
            if (node.classList.contains("checkbox")) {
              node.querySelector("span")?.replaceChildren(document.createTextNode(caption));
            } else {
              node.textContent = caption;
            }
          }
        }
        node.style.outline = object === state.selected ? "1px dashed #000" : "";
        node.style.outlineOffset = "-1px";
      }
    }
    const [node] = nodes(state.selected);
    const canResize = node && state.selected !== state.objects[0];
    state.handle.hidden = !canResize;
    if (canResize) {
      state.handle.style.left = `${node.offsetLeft + node.offsetWidth - 3}px`;
      state.handle.style.top = `${node.offsetTop + node.offsetHeight - 3}px`;
    }
  }

  function select(object) {
    if (!object || state.busy) return;
    state.selected = object;
    options.value = object.row;
    for (const input of fields.querySelectorAll("input")) {
      input.value = valueFor(object, input.name);
      input.placeholder = "";
    }
    markSet();
    if (view === "methods") renderMethods();
    else setCurrent(current);
    repaint();
  }

  function change(object, key, value) {
    const changes = state.changes.get(object.row) ?? new Map();
    changes.set(key, value);
    state.changes.set(object.row, changes);
  }

  function preview() {
    state.page = null;
    const owner = state;
    const frame = document.createElement("iframe");
    const hitArea = document.createElement("div");
    hitArea.className = "designer-hit-area";
    hitArea.setAttribute("aria-hidden", "true");
    hitArea.addEventListener("pointerdown", (event) => startDrag(event, frame, hitArea));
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
      state.page = page;
      page.body.style.userSelect = "none";
      state.handle = page.createElement("div");
      Object.assign(state.handle.style, {
        position: "absolute", width: "6px", height: "6px", background: "#000",
        border: "0", cursor: "nwse-resize", zIndex: "100", touchAction: "none",
      });
      const client = page.querySelector(".client");
      client.style.backgroundImage = "radial-gradient(circle, #000000 0.5px, transparent 0.75px)";
      client.style.backgroundSize = "8px 8px";
      client.append(state.handle);
      repaint();
    });
    frame.src = `/preview?${state.query}`;
    surface.replaceChildren(frame, hitArea);
  }

  function startDrag(event, frame, hitArea) {
    if (event.button !== 0 || state.busy || !state.page) return;
    const rect = frame.getBoundingClientRect();
    const target = state.page.elementFromPoint(event.clientX - rect.left, event.clientY - rect.top);
    const resizing = target === state.handle;
    const node = resizing ? nodes(state.selected)[0] : target?.closest("[data-vfp-name]");
    const object = resizing ? state.selected
      : node ? state.objects.find((item) => nodes(item).includes(node)) : state.objects[0];
    if (!object) return;
    event.preventDefault();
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
        change(object, "width", String(limit(width + dx, 1)));
        change(object, "height", String(limit(height + dy, 1)));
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

  async function show(project, member, notify, refresh) {
    if (opening || dialog.open) return;
    opening = true;
    try {
      const result = await request("/api/designer/open", `${project}:${member.id}`);
      state = {
        ...result, notify, refresh, project, member,
        query: new URLSearchParams({ project, asset: member.id }),
        changes: new Map(), busy: false,
      };
      title.textContent = `Form Designer - ${member.name}`;
      propertiesTitle.textContent = `Properties - ${member.name}`;
      options.replaceChildren(...state.objects.map(
        (object) => new Option(`${object.name} (${object.class})`, object.row),
      ));
      note("");
      if (!windows().propertiesHidden) openProperties(false);
      windows().open(dialog, false);
      title.focus({ preventScroll: true });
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

  function close() {
    if (state?.busy) return;
    if (state && window.codeEditor.method?.designer === state.id) {
      window.codeEditor.close();
      if (window.codeEditor.active) return;
    }
    if (state?.changes.size && !window.confirm(`Discard changes to ${state.member.name}?`)) return;
    dialog.close();
    propertiesPane.close();
    surface.replaceChildren();
    const notify = state?.notify;
    state = null;
    note("");
    notify?.();
  }

  function commitEdit() {
    if (!current || editValue.disabled) return;
    const input = inputOf(current);
    if (input.value === editValue.value) return;
    input.value = editValue.value;
    input.dispatchEvent(new Event("input", { bubbles: true }));
  }

  options.addEventListener("change", () => select(state.objects.find((object) => String(object.row) === options.value)));
  fields.addEventListener("input", (event) => {
    if (!state || state.busy || !event.target.name) return;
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
  document.getElementById("close-properties").addEventListener("click", () => {
    propertiesPane.close();
    windows().propertiesHidden = true;
    if (dialog.open) windows().activate(dialog);
  });
  dialog.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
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
    show, save, close, discard, code: codeWindow,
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
