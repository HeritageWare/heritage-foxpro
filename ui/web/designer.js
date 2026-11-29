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
  const geometry = ["left", "top", "width", "height"];
  const captionClasses = new Set(["form", "label", "commandbutton", "checkbox"]);
  const windows = () => window.workspaceWindows;
  let state;
  let opening = false;
  let current = rows[0];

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

  function showProperties(view) {
    for (const button of propertyViews) {
      const on = button.dataset.propertyView === view;
      button.setAttribute("aria-selected", String(on));
      button.tabIndex = on ? 0 : -1;
    }
    captionRow.hidden = view === "layout";
    setCurrent(current);
  }

  for (const button of propertyViews) {
    button.addEventListener("click", () => showProperties(button.dataset.propertyView));
  }

  function sync() {
    const busy = Boolean(state?.busy);
    closeButton.disabled = busy;
    options.disabled = busy;
    for (const input of fields.querySelectorAll("input")) {
      input.disabled = busy || (input.name === "caption" && !captionClasses.has(state?.selected?.class.toLowerCase()));
    }
    editValue.disabled = !current || inputOf(current).disabled;
    acceptEdit.disabled = cancelEdit.disabled = editValue.disabled;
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
    setCurrent(current);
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
    show, save, close, discard,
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
