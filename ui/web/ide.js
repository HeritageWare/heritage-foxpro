(() => {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const native = window.webkit?.messageHandlers;
  const projectState = native?.projectState;
  const folderPicker = native?.chooseProjectFolder;
  const openProject = native?.openProject;
  const openForm = native?.openForm;
  const windowControl = native?.windowControl;
  const mdi = () => window.workspaceWindows;

  const projectWindow = $("project-manager");
  const projectTitle = $("project-title");
  const tabs = $("project-tabs");
  const tree = $("member-tree");
  const projectStatus = $("project-status");
  const modifyButton = $("modify-member");
  const contextButton = $("context-member");
  const memberDescription = $("member-description");
  const memberPathField = $("member-path");
  const collapseButton = $("project-collapse");
  const commandWindow = $("command-window");
  const commandInput = $("command-input");
  const propertiesWindow = $("designer-properties");
  const screenOutput = $("screen-output");
  const formSession = $("form-session");
  const outputLink = $("output-link");
  const otherForms = $("other-active-forms");
  const clearEvents = $("clear-events");
  const workspaceStatus = $("workspace-status");
  const workspaceMode = $("workspace-mode");
  const workspaceLocation = $("workspace-location");
  const openDialog = $("open-file");
  const openList = $("open-project");
  const newFile = $("new-file");
  const createProject = $("create-project");
  const projectName = $("new-project-name");
  const createStatus = $("create-project-status");
  const chooseDirectory = $("choose-project-directory");
  const memberEditor = $("project-member-edit");
  const memberFile = $("project-member-file");
  const memberPathLabel = $("project-member-path-label");
  const memberEditStatus = $("project-member-edit-status");
  const buildPlan = $("project-build-plan");
  const buildStatus = $("project-build-plan-status");
  const buildOutput = $("project-build-plan-output");
  const browseWindow = $("browse-window");
  const browseTitle = $("browse-title");
  const browseTable = $("browse-table");
  const browseStatus = $("browse-status");
  const browsePrevious = $("browse-previous");
  const browseNext = $("browse-next");
  const doWindow = $("do-window");
  const doPicker = $("do-member");
  const dataSession = $("data-session");
  const aliasList = $("data-session-aliases");
  const sessionBrowse = $("data-session-browse");
  const sessionOpen = $("data-session-open");
  const sessionCloseArea = $("data-session-close-area");
  const sessionDeleted = $("data-session-deleted");
  const sessionRecord = $("data-session-record");
  const sessionPath = $("data-session-path");
  const sessionStatus = $("data-session-status");
  const openTable = $("data-session-open-table");
  const openTablePath = $("data-session-table");
  const openTableChoices = $("data-session-tables");
  const openTableStatus = $("data-session-open-status");
  const newMember = $("project-new-member");
  const newMemberKind = $("project-new-kind");
  const newMemberPath = $("project-new-path");
  const newMemberStatus = $("project-new-status");
  const documentView = $("document-view");
  const documentList = $("document-view-list");
  const documentSource = $("document-view-source");
  const documentStatus = $("document-view-status");

  // Visual FoxPro 9 Project Manager hierarchy (FoxPro.h project categories).
  const TREE = [
    { name: "Data", kinds: ["Databases", "Free Tables", "Queries"] },
    { name: "Documents", kinds: ["Forms", "Reports", "Labels"] },
    { name: "Classes", kinds: ["Class Libraries"] },
    { name: "Code", kinds: ["Programs", "API Libraries", "Applications"] },
    { name: "Other", kinds: ["Menus", "Text Files", "Other Files"] },
  ];
  const KIND_ICON = {
    Databases: "db-dbc", "Free Tables": "table-dbf", Queries: "query-qpr", Forms: "form-scx",
    Reports: "report-frx", Labels: "label-lbx", "Class Libraries": "classlib-vcx", Programs: "program-prg",
    "API Libraries": "api-fll", Applications: "app-exe", Menus: "menu-mnx", "Text Files": "text-txt",
    "Other Files": "other-file",
  };
  const KIND_CATEGORY = new Map(TREE.flatMap(({ name, kinds }) => kinds.map((kind) => [kind, name])));

  let catalog = { projects: [], selected: null, canCreate: false };
  let canCreate = false;
  let creating = false;
  let editingMember = false;
  let creatingMember = false;
  let suggestedPath = "";
  let memberEdit;
  let project = null;
  let projectInfo = null;
  let projectRequest = null;
  let entries = [];
  let selectedKey = null;
  let category = "All";
  const collapsed = new Set();
  let running = false;
  let commandPending = false;
  let runBlock = null;
  let browseRequest;
  let browseOwner = null;
  let browseStart = 0;
  let trackingRun = 0;
  let activeForms = new Set();
  let treeIds = 0;

  function element(tag, value, className) {
    const node = document.createElement(tag);
    if (value) node.textContent = value;
    if (className) node.className = className;
    return node;
  }

  function icon(name, className) {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("class", className ? `vfp-icon ${className}` : "vfp-icon");
    svg.setAttribute("viewBox", "0 0 16 16");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");
    const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
    use.setAttribute("href", `#icon-${name}`);
    svg.append(use);
    return svg;
  }

  function status(node, message, error = false) {
    node.textContent = message;
    node.classList.toggle("error", error);
  }

  function setStatus(message, error = false) {
    status(workspaceStatus, message, error);
  }

  async function requestJson(url, options) {
    const response = await fetch(url, { ...options, redirect: "error" });
    if (!response.ok) {
      const error = new Error((await response.text()).trim() || `Request failed (HTTP ${response.status}).`);
      error.status = response.status;
      throw error;
    }
    return response.json();
  }

  function post(url, body) {
    return requestJson(url, {
      method: "POST",
      headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
      body,
    });
  }

  // Status bar: the most recent message from the workspace, designer or editor wins.
  const messageSpans = ["workspace-status", "designer-status", "code-status"].map($);
  new MutationObserver((records) => {
    for (const record of records) {
      const target = record.target.nodeType === Node.TEXT_NODE ? record.target.parentElement : record.target;
      const span = messageSpans.find((item) => item === target || item.contains(target));
      if (span?.textContent) for (const item of messageSpans) item.toggleAttribute("data-latest", item === span);
    }
    if (!messageSpans.some((item) => item.hasAttribute("data-latest") && item.textContent)) {
      const fallback = messageSpans.find((item) => item.textContent);
      for (const item of messageSpans) item.toggleAttribute("data-latest", item === fallback);
    }
  }).observe(document.querySelector(".status-message"), { childList: true, characterData: true, subtree: true });

  // _SCREEN output -------------------------------------------------------------
  function appendScreen(node) {
    screenOutput.append(node);
    while (screenOutput.childElementCount > 400) screenOutput.firstElementChild.remove();
    screenOutput.scrollTop = screenOutput.scrollHeight;
  }

  function limited(text) {
    return text.length > 65536 ? `${text.slice(0, 65536)}\n[Display limit reached.]` : text;
  }

  function writeScreen(text, className) {
    if (text) appendScreen(element("pre", limited(text), className));
  }

  function clearScreen() {
    screenOutput.replaceChildren();
    runBlock = null;
  }

  function runOutput() {
    if (!runBlock?.isConnected) {
      runBlock = element("pre", "", "screen-run");
      appendScreen(runBlock);
    }
    return runBlock;
  }

  function renderDiagnostic(diagnostic) {
    const section = element("div", "", "program-diagnostic");
    const heading = diagnostic.code != null ? `Program Error · VFP ${diagnostic.code}` :
      diagnostic.kind === "host" ? "Host Error" : "Program Error";
    const where = [diagnostic.program, `line ${diagnostic.line}`].filter(Boolean).join(" · ");
    section.append(element("strong", heading), element("span", where, "program-diagnostic-location"));
    section.append(element("div", limited(diagnostic.message), "error"));
    const url = diagnostic.reference?.url;
    if (url && /^https:\/\/www\.vfphelp\.com\/vfp9\/html\/[\w-]+\.htm$/.test(url)) {
      const help = element("a", `VFP Help · ${diagnostic.code}`);
      help.href = url;
      help.target = "_blank";
      help.rel = "noopener";
      help.title = diagnostic.reference.title;
      help.addEventListener("click", (event) => {
        if (native?.openDocumentation) {
          event.preventDefault();
          native.openDocumentation.postMessage(url);
        }
      });
      section.append(help);
    }
    return section;
  }

  // Command window ---------------------------------------------------------------
  function showCommand() {
    mdi().open(commandWindow, false);
    commandInput.focus();
    if (commandInput.selectionStart === 0 && commandInput.value) {
      commandInput.setSelectionRange(commandInput.value.length, commandInput.value.length);
    }
  }

  function hideCommand() {
    commandWindow.close();
  }

  function toggleCommand() {
    if (commandWindow.open) hideCommand();
    else showCommand();
  }

  function trimCommandBuffer() {
    const limit = 65536;
    if (commandInput.value.length <= limit) return;
    const cut = commandInput.value.indexOf("\n", commandInput.value.length - limit);
    if (cut < 0) return;
    const caret = commandInput.selectionStart - cut - 1;
    commandInput.value = commandInput.value.slice(cut + 1);
    commandInput.setSelectionRange(Math.max(0, caret), Math.max(0, caret));
  }

  async function runCommand(source) {
    const text = source.replace(/\s+$/, "");
    if (!text.trim()) return;
    if (/^\s*CLEA(?:R)?\s*$/i.test(text)) {
      clearScreen();
      return;
    }
    commandPending = true;
    commandInput.setAttribute("aria-busy", "true");
    try {
      const result = await post("/api/command", text);
      writeScreen(result.output);
      if (result.diagnostic) appendScreen(renderDiagnostic(result.diagnostic));
      else writeScreen(result.error, "error");
    } catch (error) {
      writeScreen(error.message, "error");
    } finally {
      commandPending = false;
      commandInput.removeAttribute("aria-busy");
      updateUI();
      refreshSession();
    }
  }

  commandInput.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || event.shiftKey || event.altKey || event.isComposing) return;
    event.preventDefault();
    if (commandPending) return;
    const value = commandInput.value;
    const start = commandInput.selectionStart;
    let end = commandInput.selectionEnd;
    if (end > start && value[end - 1] === "\n") end--;
    const lineStart = start === 0 ? 0 : value.lastIndexOf("\n", start - 1) + 1;
    let lineEnd = value.indexOf("\n", end);
    if (lineEnd < 0) lineEnd = value.length;
    const source = value.slice(lineStart, lineEnd);
    let caret = lineEnd + 1;
    if (lineEnd === value.length) {
      commandInput.value = `${value}\n`;
      caret = commandInput.value.length;
    }
    commandInput.setSelectionRange(caret, caret);
    trimCommandBuffer();
    runCommand(source);
  });
  $("hide-command").addEventListener("click", hideCommand);

  // Project Manager ---------------------------------------------------------------
  function kindOf(entry) {
    const kind = entry.kind === "Tables" ? "Free Tables" : entry.kind;
    return KIND_CATEGORY.has(kind) ? kind : "Other Files";
  }

  function baseName(name) {
    return name.split(/[\\/]/).at(-1) || name;
  }

  function selectedEntry() {
    if (!selectedKey?.startsWith("file:")) return null;
    const id = Number(selectedKey.slice(5));
    return entries.find((entry) => entry.id === id) ?? null;
  }

  function memberPath(entry) {
    const directory = projectInfo?.path?.includes("/") ? projectInfo.path.slice(0, projectInfo.path.lastIndexOf("/") + 1) : "";
    return `${directory}${entry.name.replaceAll("\\", "/")}`;
  }

  function treeItem(key, label, iconName, level, children) {
    const item = document.createElement("li");
    const id = `tree-node-${++treeIds}`;
    item.id = id;
    item.dataset.key = key;
    item.tabIndex = -1;
    item.setAttribute("role", "treeitem");
    item.setAttribute("aria-level", String(level));
    item.setAttribute("aria-selected", "false");
    item.setAttribute("aria-labelledby", `${id}-label`);
    const row = element("div", "", "tree-row");
    const toggle = element("span", "", "tree-toggle");
    toggle.setAttribute("aria-hidden", "true");
    const text = element("span", "", "tree-label");
    text.id = `${id}-label`;
    text.append(label);
    row.append(toggle, icon(iconName), text);
    item.append(row);
    if (children?.length) {
      item.setAttribute("aria-expanded", String(!collapsed.has(key)));
      const group = document.createElement("ul");
      group.setAttribute("role", "group");
      group.append(...children);
      item.append(group);
    }
    return { item, row, text };
  }

  function fileItem(entry, level) {
    const kind = kindOf(entry);
    const label = document.createDocumentFragment();
    label.append(baseName(entry.name));
    const flags = [entry.main && "Main", entry.excluded && "Excluded", !entry.available && "Unavailable"].filter(Boolean);
    if (flags.length) label.append(element("span", ` ${flags.join(" ")}`, "sr-only"));
    const { item, row } = treeItem(`file:${entry.id}`, label, KIND_ICON[kind], level, null);
    item.classList.toggle("tree-main", entry.main);
    item.classList.toggle("tree-unavailable", !entry.available);
    item.title = memberPath(entry);
    if (entry.excluded) row.insertBefore(icon("excluded", "tree-excluded"), row.children[1]);
    return item;
  }

  function kindItem(kind, level) {
    const files = entries.filter((entry) => kindOf(entry) === kind)
      .sort((a, b) => baseName(a.name).localeCompare(baseName(b.name), undefined, { sensitivity: "base" }))
      .map((entry) => fileItem(entry, level + 1));
    return treeItem(`kind:${kind}`, kind, KIND_ICON[kind], level, files).item;
  }

  function categoryItem(group) {
    const key = `cat:${group.name}`;
    const open = !collapsed.has(key);
    return treeItem(key, group.name, open ? "folder-open" : "folder-closed", 1,
      group.kinds.map((kind) => kindItem(kind, 2))).item;
  }

  function treeItems() {
    return Array.from(tree.querySelectorAll("[role='treeitem']"));
  }

  function visibleItems() {
    return treeItems().filter((item) => !item.parentElement.closest("li[aria-expanded='false']"));
  }

  function renderTree() {
    const roots = category === "All" ? TREE.map(categoryItem)
      : TREE.find((group) => group.name === category).kinds.map((kind) => kindItem(kind, 1));
    tree.replaceChildren(...roots);
    if (!treeItems().some((item) => item.dataset.key === selectedKey)) selectedKey = visibleItems()[0]?.dataset.key ?? null;
    applySelection(false);
  }

  function applySelection(focus) {
    let current = null;
    for (const item of treeItems()) {
      const on = item.dataset.key === selectedKey;
      item.setAttribute("aria-selected", String(on));
      item.tabIndex = on ? 0 : -1;
      if (on) current = item;
    }
    if (!current) {
      const first = visibleItems()[0];
      if (first) first.tabIndex = 0;
    }
    if (focus) current?.focus({ preventScroll: true });
    current?.querySelector(":scope > .tree-row")?.scrollIntoView({ block: "nearest" });
    updateUI();
  }

  function selectNode(key, focus = true) {
    selectedKey = key;
    applySelection(focus);
  }

  function toggleNode(key, expand) {
    const open = !collapsed.has(key);
    const next = expand ?? !open;
    if (next === open) return;
    if (next) collapsed.delete(key);
    else collapsed.add(key);
    const focused = tree.contains(document.activeElement);
    renderTree();
    if (focused) treeItems().find((item) => item.dataset.key === (selectedKey ?? key))?.focus({ preventScroll: true });
  }

  function selectCategory(value) {
    category = value;
    for (const tab of tabs.querySelectorAll("[role='tab']")) {
      const on = tab.dataset.category === category;
      tab.setAttribute("aria-selected", String(on));
      tab.tabIndex = on ? 0 : -1;
    }
  }

  function canRun(entry) {
    return Boolean(entry?.available && (entry.view === "form" ||
      (entry.view === "source" && /\.(prg|qpr)$/i.test(entry.name))));
  }

  function editorFor(entry) {
    return entry.view === "source"
      ? { editor: window.codeEditor, busy: window.codeEditor.active, win: "code-editor" }
      : { editor: window.formDesigner, busy: window.formDesigner.open, win: "form-designer" };
  }

  function canModify(entry) {
    if (!entry?.available || !["form", "source"].includes(entry.view)) return false;
    const { editor, busy } = editorFor(entry);
    return !busy || (editor.member?.id === entry.id && editor.project === project);
  }

  function contextAction() {
    const entry = selectedEntry();
    if (!entry) return { label: "Run", enabled: false };
    switch (kindOf(entry)) {
      case "Free Tables":
        return { label: "Browse", enabled: entry.available && entry.view === "table", run: () => openBrowse(entry) };
      case "Reports": case "Labels":
        return { label: "Preview", enabled: false, title: "Report and label preview is pending." };
      case "Databases":
        return { label: "Open", enabled: false, title: "Opening databases is pending." };
      case "Queries": case "Forms": case "Menus": case "Programs":
        return { label: "Run", enabled: canRun(entry) && !running, run: () => runMember(entry) };
      default:
        return { label: "Run", enabled: false };
    }
  }

  function mainMember() {
    const mains = entries.filter((entry) => entry.main);
    return mains.length === 1 ? mains[0] : null;
  }

  function activeDocument() {
    const win = mdi()?.active;
    if (win?.id === "code-editor" && window.codeEditor.active) return "code";
    if ((win?.id === "form-designer" || win?.id === "designer-properties") && window.formDesigner.open) return "designer";
    const top = mdi()?.topmost((item) => (item.id === "code-editor" && window.codeEditor.active) ||
      (item.id === "form-designer" && window.formDesigner.open));
    return top?.id === "code-editor" ? "code" : top ? "designer" : null;
  }

  function documentDirty(doc = activeDocument()) {
    return doc === "code" ? window.codeEditor.dirty : doc === "designer" ? window.formDesigner.dirty : false;
  }

  function currentRunTarget() {
    const doc = activeDocument();
    if (doc === "designer") return { project: window.formDesigner.project, entry: window.formDesigner.member, dirty: window.formDesigner.dirty };
    if (doc === "code") return { project: window.codeEditor.project, entry: window.codeEditor.member, dirty: window.codeEditor.dirty };
    const entry = selectedEntry();
    return canRun(entry) ? { project, entry, dirty: false } : null;
  }

  function canRunCurrent() {
    if (running) return false;
    const target = currentRunTarget();
    if (target && canRun(target.entry)) return !target.dirty;
    return entries.some(canRun);
  }

  function updateUI() {
    const entry = selectedEntry();
    modifyButton.disabled = !canModify(entry);
    const context = contextAction();
    contextButton.textContent = context.label;
    contextButton.disabled = !context.enabled;
    if (context.title) contextButton.title = context.title;
    else contextButton.removeAttribute("title");
    memberDescription.textContent = entry && !entry.available ? "The file is not available in the project folder." : "";
    memberPathField.textContent = entry ? memberPath(entry) : "";
    memberPathField.title = memberPathField.textContent;
    workspaceLocation.textContent = project === null ? "" : projectInfo?.path ?? "";
    const doc = activeDocument();
    workspaceMode.textContent = running ? "Running…"
      : doc === "code" ? (window.codeEditor.dirty ? "Code Editor · Unsaved" : "Code Editor")
      : doc === "designer" ? (window.formDesigner.dirty ? "Form Designer · Unsaved" : "Form Designer")
      : "Ready";
    if (dataSession.open) updateSessionDetails();
    window.refreshWorkspaceMenus?.();
    projectState?.postMessage({
      open: project !== null,
      runnable: canRun(entry) && !running,
      modifiable: canModify(entry),
      designer: window.formDesigner.open,
      dirty: window.formDesigner.dirty || window.codeEditor.dirty,
    });
  }

  async function fetchProject(id, signal) {
    const query = new URLSearchParams({ project: id });
    try {
      return await requestJson(`/api/project?${query}`, { signal });
    } catch (error) {
      if (error.status !== 404) throw error;
      return requestJson(`/api/project/open?${query}`, { signal });
    }
  }

  async function selectProject(id) {
    projectRequest?.abort();
    setProjectCollapsed(false);
    project = id;
    entries = [];
    projectInfo = null;
    selectedKey = null;
    collapsed.clear();
    selectCategory("All");
    tree.replaceChildren();
    if (id === null) {
      projectWindow.close();
      status(projectStatus, "");
      updateUI();
      return;
    }
    projectRequest = new AbortController();
    const { signal } = projectRequest;
    setStatus("Loading project…");
    try {
      const data = await fetchProject(id, signal);
      if (signal.aborted) return;
      entries = data.entries;
      const listed = catalog.projects.find((item) => item.id === id);
      projectInfo = { name: data.name ?? listed?.name ?? "Project", path: data.path ?? listed?.path ?? "" };
      projectTitle.textContent = `Project Manager - ${projectInfo.name}`;
      const main = entries.find((entry) => entry.main && entry.available);
      selectedKey = main ? `file:${main.id}` : null;
      renderTree();
      mdi().open(projectWindow, false);
      applySelection(true);
      status(projectStatus, entries.length ? `${entries.length} files` : "This project has no files.");
      setStatus("");
    } catch (error) {
      if (!signal.aborted) setStatus(error.message, true);
    }
  }

  function closeProject() {
    selectProject(null);
  }

  function showProject() {
    if (project === null) showOpen();
    else mdi().open(projectWindow);
  }

  tabs.addEventListener("click", (event) => {
    const tab = event.target.closest("[role='tab'][data-category]");
    if (!tab) return;
    // A tab of the collapsed (docked) Project Manager expands it back, like VFP 9.
    if (projectWindow.classList.contains("is-collapsed")) setProjectCollapsed(false);
    selectCategory(tab.dataset.category);
    renderTree();
  });
  tabs.addEventListener("keydown", (event) => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const list = Array.from(tabs.querySelectorAll("[role='tab']"));
    const index = list.findIndex((tab) => tab.dataset.category === category);
    const next = event.key === "Home" ? 0 : event.key === "End" ? list.length - 1
      : (index + (event.key === "ArrowRight" ? 1 : -1) + list.length) % list.length;
    selectCategory(list[next].dataset.category);
    renderTree();
    list[next].focus();
  });
  tree.addEventListener("click", (event) => {
    const item = event.target.closest("[role='treeitem']");
    if (!item) return;
    if (event.target.closest(".tree-toggle")) {
      selectedKey = item.dataset.key;
      toggleNode(item.dataset.key);
      treeItems().find((node) => node.dataset.key === selectedKey)?.focus({ preventScroll: true });
    } else selectNode(item.dataset.key);
  });
  tree.addEventListener("dblclick", (event) => {
    const item = event.target.closest("[role='treeitem']");
    if (!item || event.target.closest(".tree-toggle")) return;
    if (item.hasAttribute("aria-expanded")) toggleNode(item.dataset.key);
    else defaultAction();
  });
  tree.addEventListener("keydown", (event) => {
    const item = event.target.closest("[role='treeitem']");
    if (!item || event.altKey || event.ctrlKey || event.metaKey) return;
    const list = visibleItems();
    const index = list.indexOf(item);
    const key = item.dataset.key;
    const expandable = item.hasAttribute("aria-expanded");
    const open = item.getAttribute("aria-expanded") === "true";
    let handled = true;
    switch (event.key) {
      case "ArrowDown": if (list[index + 1]) selectNode(list[index + 1].dataset.key); break;
      case "ArrowUp": if (list[index - 1]) selectNode(list[index - 1].dataset.key); break;
      case "Home": if (list[0]) selectNode(list[0].dataset.key); break;
      case "End": if (list.length) selectNode(list.at(-1).dataset.key); break;
      case "ArrowRight":
        if (expandable && !open) toggleNode(key, true);
        else if (expandable) selectNode(item.querySelector("[role='treeitem']").dataset.key);
        break;
      case "ArrowLeft": {
        const parent = item.parentElement.closest("[role='treeitem']");
        if (expandable && open) toggleNode(key, false);
        else if (parent) selectNode(parent.dataset.key);
        break;
      }
      case "+": if (expandable) toggleNode(key, true); break;
      case "-": if (expandable) toggleNode(key, false); break;
      case "Enter": if (expandable) toggleNode(key); else defaultAction(); break;
      default: handled = false;
    }
    if (handled) event.preventDefault();
  });

  function defaultAction() {
    const entry = selectedEntry();
    if (!entry) return;
    if (canModify(entry)) modifyMember(entry);
    else if (entry.available && entry.view === "table") openBrowse(entry);
  }

  function setProjectCollapsed(folded) {
    if (projectWindow.open) mdi().setCollapsed(projectWindow, folded);
    else projectWindow.classList.remove("is-collapsed", "is-docked-strip");
    collapseButton.setAttribute("aria-expanded", String(!folded));
    collapseButton.setAttribute("aria-label", folded ? "Expand Project Manager" : "Collapse Project Manager");
    collapseButton.title = folded ? "Expand" : "Collapse";
    collapseButton.querySelector("use").setAttribute("href", folded ? "#icon-expand-down" : "#icon-collapse-up");
  }

  collapseButton.addEventListener("click", () => {
    const folded = !projectWindow.classList.contains("is-collapsed");
    setProjectCollapsed(folded);
    if (!folded) applySelection(true);
  });
  $("close-project").addEventListener("click", closeProject);
  modifyButton.addEventListener("click", () => modifyMember());
  contextButton.addEventListener("click", () => contextAction().run?.());

  function modifyMember(entry = selectedEntry()) {
    if (!canModify(entry)) return;
    const { editor, busy, win } = editorFor(entry);
    if (busy) {
      mdi().activate(win);
      return;
    }
    if (entry.view === "source") editor.open(project, entry, updateUI, updateUI);
    else editor.show(project, entry, updateUI, updateUI);
  }

  // Catalog, Open and Create ------------------------------------------------------
  function applyProjects(data) {
    catalog = data;
    canCreate = data.canCreate;
    if (data.projects.some((item) => item.id === data.selected)) {
      selectProject(data.selected);
    } else {
      if (!data.projects.length) showCommand();
      setStatus(data.projects.length ? "Choose File → Open to open a project." : "No projects are open.");
    }
    updateUI();
  }

  async function loadProjects() {
    try {
      applyProjects(await requestJson("/api/projects"));
      if (canCreate && typeof window.heritageNewProjectName === "string") {
        showCreateProject(window.heritageNewProjectName);
        delete window.heritageNewProjectName;
      }
    } catch (error) {
      setStatus(error.message, true);
    } finally {
      updateUI();
    }
  }

  function showOpen() {
    if (!catalog.projects.length && openProject) {
      openProject.postMessage("open");
      return;
    }
    openList.replaceChildren(...catalog.projects.map((item) => {
      const option = new Option(item.name, item.id);
      option.title = item.path;
      return option;
    }));
    if (project !== null) openList.value = String(project);
    else if (openList.options.length) openList.selectedIndex = 0;
    $("open-browse").hidden = !openProject;
    openDialog.showModal();
    openList.focus();
  }

  $("open-form").addEventListener("submit", (event) => {
    event.preventDefault();
    if (openList.value === "") return;
    openDialog.close();
    selectProject(Number(openList.value));
  });
  openList.addEventListener("dblclick", (event) => {
    if (event.target.closest("option")) $("open-form").requestSubmit();
  });
  $("open-browse").addEventListener("click", () => {
    openDialog.close();
    openProject?.postMessage("open");
  });

  function showCreateProject(name = "") {
    projectName.value = name;
    status(createStatus, canCreate ? "The project is saved in the open workspace directory."
      : "Choose a directory to save the project.");
    chooseDirectory.hidden = !folderPicker;
    createProject.querySelector('[type="submit"]').disabled = !canCreate;
    createProject.showModal();
    (canCreate ? projectName : chooseDirectory).focus();
  }

  $("new-project-file").addEventListener("click", () => {
    newFile.close();
    showCreateProject();
  });
  chooseDirectory.addEventListener("click", () => folderPicker?.postMessage(projectName.value));
  createProject.addEventListener("cancel", (event) => {
    if (creating) event.preventDefault();
  });
  $("create-project-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (creating || !canCreate) return;
    creating = true;
    const controls = [...createProject.querySelectorAll("input, button")];
    for (const control of controls) control.disabled = true;
    try {
      const data = await post("/api/project/create", projectName.value);
      createProject.close();
      applyProjects(data);
    } catch (error) {
      status(createStatus, error.message, true);
    } finally {
      creating = false;
      for (const control of controls) control.disabled = false;
      if (createProject.open) projectName.focus();
    }
  });

  // Project member edits -----------------------------------------------------------
  function showMemberEditor(action) {
    const entry = selectedEntry();
    const titles = { add: "Add File", remove: "Remove File", main: "Set Main", include: "Include", exclude: "Exclude" };
    const adding = action === "add";
    if (!adding && !entry) return;
    memberEdit = { action, project, member: entry };
    $("project-member-edit-title").textContent = titles[action];
    memberFile.value = "";
    memberPathLabel.hidden = !adding;
    memberFile.required = adding;
    status(memberEditStatus, adding ? "Enter a path relative to the project directory."
      : action === "remove" ? `Remove ${entry.name} from the project. The source file stays on disk.`
      : entry.name);
    memberEditor.showModal();
    (adding ? memberFile : memberEditor.querySelector('[type="submit"]')).focus();
  }

  memberEditor.addEventListener("cancel", (event) => {
    if (editingMember) event.preventDefault();
  });
  $("project-member-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (editingMember) return;
    editingMember = true;
    const { action, project: id, member: entry } = memberEdit;
    const payload = [id, action, ...(action === "add" ? [memberFile.value] : [entry.id, entry.name])];
    const controls = [...memberEditor.querySelectorAll("input, button")];
    for (const control of controls) control.disabled = true;
    try {
      await post("/api/project/edit", payload.join("\n"));
      memberEditor.close();
      const keep = action === "add" ? null : entry?.name;
      const added = action === "add" ? memberFile.value.replaceAll("/", "\\").toLowerCase() : null;
      await selectProject(id);
      const match = entries.find((item) => (keep && item.name === keep) ||
        (added && item.name.replaceAll("/", "\\").toLowerCase() === added));
      if (match) selectNode(`file:${match.id}`);
    } catch (error) {
      status(memberEditStatus, error.message, true);
    } finally {
      editingMember = false;
      for (const control of controls) control.disabled = false;
    }
  });

  // Project → New File / Project Manager New…: creates a starter member and selects it in the tree.
  const NEW_KIND = { Programs: "P", Forms: "K", "Free Tables": "D", Queries: "Q", "Text Files": "T" };
  const NEW_STEM = { P: "program", K: "form", D: "table", Q: "query", T: "text" };

  function inferNewKind() {
    if (selectedKey?.startsWith("kind:")) return NEW_KIND[selectedKey.slice(5)] ?? null;
    const entry = selectedEntry();
    return entry ? NEW_KIND[kindOf(entry)] ?? null : null;
  }

  function newMemberOption() {
    return newMemberKind.selectedOptions[0] ?? newMemberKind.options[0];
  }

  function suggestMemberPath() {
    const extension = newMemberOption().dataset.extension;
    const stem = NEW_STEM[newMemberKind.value] ?? "file";
    const taken = new Set(entries.map((entry) => baseName(entry.name).toLowerCase()));
    let index = 1;
    while (taken.has(`${stem}${index}.${extension}`)) index++;
    return `${stem}${index}.${extension}`;
  }

  function showNewMember() {
    if (project === null || creatingMember) return;
    const inferred = inferNewKind();
    if (inferred) newMemberKind.value = inferred;
    suggestedPath = suggestMemberPath();
    newMemberPath.value = suggestedPath;
    status(newMemberStatus, inferred ? `Creates a new ${newMemberOption().dataset.kind.replace(/s$/, "").toLowerCase()} in the project directory.`
      : "Choose a file type and enter a path relative to the project directory.");
    newMember.showModal();
    (inferred ? newMemberPath : newMemberKind).focus();
    if (inferred) newMemberPath.select();
  }

  newMemberKind.addEventListener("change", () => {
    if (newMemberPath.value === suggestedPath || !newMemberPath.value.trim()) {
      suggestedPath = suggestMemberPath();
      newMemberPath.value = suggestedPath;
    }
  });
  newMember.addEventListener("cancel", (event) => {
    if (creatingMember) event.preventDefault();
  });
  $("project-new-member-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (creatingMember || project === null) return;
    const option = newMemberOption();
    let path = newMemberPath.value.trim();
    if (!path) return;
    if (!/\.[^\\/.]+$/.test(path)) path += `.${option.dataset.extension}`;
    creatingMember = true;
    const id = project;
    const controls = [...newMember.querySelectorAll("input, select, button")];
    for (const control of controls) control.disabled = true;
    try {
      await post("/api/project/new-file", `${id}\n${option.value}\n${path}`);
      newMember.close();
      const previous = category;
      await selectProject(id);
      const wanted = path.replaceAll("/", "\\").toLowerCase();
      const match = entries.find((item) => item.name.replaceAll("/", "\\").toLowerCase() === wanted);
      const home = match ? KIND_CATEGORY.get(kindOf(match)) : null;
      selectCategory(previous === "All" || previous === home || !home ? previous : home);
      renderTree();
      if (match) selectNode(`file:${match.id}`);
      setStatus(`${path} added to the project.`);
    } catch (error) {
      status(newMemberStatus, error.message, true);
    } finally {
      creatingMember = false;
      for (const control of controls) control.disabled = false;
      if (newMember.open) newMemberPath.focus();
    }
  });

  async function showBuildPlan() {
    buildOutput.replaceChildren();
    status(buildStatus, "Reading project members…");
    buildPlan.showModal();
    try {
      const { members, issues } = await requestJson(`/api/project/build-plan?${new URLSearchParams({ project })}`);
      status(buildStatus, issues.length ? "Project issues" : "Explicit project members are ready for review.");
      const list = document.createElement("ul");
      for (const issue of issues) list.append(element("li", issue));
      if (issues.length) buildOutput.append(list);
      const table = document.createElement("table");
      const header = table.createTHead().insertRow();
      for (const label of ["Member", "State"]) {
        const cell = element("th", label);
        cell.scope = "col";
        header.append(cell);
      }
      const body = table.createTBody();
      for (const item of members) {
        const row = body.insertRow();
        row.insertCell().textContent = item.name;
        row.insertCell().textContent = item.main ? `${item.state} · Main` : item.state;
      }
      buildOutput.append(table);
    } catch (error) {
      status(buildStatus, error.message, true);
    }
  }

  // Running programs and forms -----------------------------------------------------
  function formUrl(output) {
    const url = new URL(output, window.location.href);
    const localHosts = [window.location.hostname, "localhost", "127.0.0.1", "[::1]"];
    if (!output.trim() || !["http:", "https:"].includes(url.protocol) ||
        !localHosts.includes(url.hostname) || url.username || url.password ||
        !/^\/(?:forms\/[1-9][0-9]*\/)?$/.test(url.pathname) || url.search || url.hash) {
      throw new Error("The run returned an invalid local form address.");
    }
    return url.href;
  }

  function syncFormSession() {
    formSession.hidden = outputLink.hidden && !otherForms.childElementCount && clearEvents.hidden;
  }

  function clearFormLinks() {
    outputLink.hidden = true;
    outputLink.removeAttribute("href");
    otherForms.replaceChildren();
    activeForms.clear();
    clearEvents.hidden = true;
    clearEvents.disabled = false;
    syncFormSession();
  }

  function formLabel(address) {
    const index = new URL(address).pathname.split("/")[2] ?? "1";
    return `Open form ${index}`;
  }

  function openActiveForms(urls, launchForm) {
    outputLink.hidden = !urls.length;
    if (urls.length) {
      outputLink.href = urls[0];
      outputLink.textContent = urls.length === 1 ? "Open interactive form" : formLabel(urls[0]);
    } else {
      outputLink.removeAttribute("href");
    }
    otherForms.replaceChildren();
    for (const [index, address] of urls.entries()) {
      if (index > 0) {
        const link = element("a", formLabel(address), "output-link");
        link.href = address;
        link.target = "_blank";
        link.rel = "noopener noreferrer";
        if (openForm) link.addEventListener("click", (event) => {
          event.preventDefault();
          openForm.postMessage(address);
        });
        otherForms.append(link);
      }
      if (launchForm && openForm && !activeForms.has(address)) openForm.postMessage(address);
    }
    activeForms = new Set(urls);
    syncFormSession();
  }

  function showActiveRun(result, name, launchForm) {
    const urls = (result.forms ?? [result.output]).map(formUrl);
    openActiveForms(urls, launchForm);
    runOutput().textContent = result.programOutput ?? "";
    clearEvents.hidden = !result.waiting;
    clearEvents.disabled = false;
    syncFormSession();
    setStatus(result.waiting ? `${name} is processing events.` : `${name} is ready.`);
  }

  function showRunResult(result, name) {
    runOutput().textContent = result.output ?? "";
    if (result.kind === "error") {
      setStatus(`${name} stopped.`, true);
      appendScreen(renderDiagnostic(result.diagnostic));
    } else if (result.kind === "failure") {
      setStatus(result.message, true);
      writeScreen(result.message, "error");
    } else {
      setStatus(result.output ? `Completed ${name}.` : `Completed ${name} with no output.`);
    }
  }

  function trackForms(token, name, launchForm, revision) {
    window.setTimeout(async () => {
      if (token !== trackingRun) return;
      try {
        const result = await requestJson("/api/run/status");
        if (token !== trackingRun) return;
        if (result.kind === "active") {
          trackForms(token, name, launchForm, revision);
          return;
        }
        if (result.kind === "url") {
          if (result.revision !== revision) showActiveRun(result, name, launchForm);
          trackForms(token, name, launchForm, result.revision);
          return;
        }
        clearFormLinks();
        windowControl?.postMessage("close-form");
        if (result.kind === "idle") setStatus("Form session closed.");
        else showRunResult(result, name);
      } catch (error) {
        if (token === trackingRun) setStatus(error.message, true);
      }
    }, 350);
  }

  clearEvents.addEventListener("click", async () => {
    clearEvents.disabled = true;
    try {
      await post("/api/run/clear-events", "1");
    } catch (error) {
      clearEvents.disabled = false;
      setStatus(error.message, true);
    }
  });

  async function run(endpoint, body, name, launchForm) {
    if (running) return;
    running = true;
    updateUI();
    const token = ++trackingRun;
    clearFormLinks();
    runBlock = null;
    setStatus(`Running ${name}…`);
    try {
      const result = await post(endpoint, body);
      if (result.kind === "url") {
        windowControl?.postMessage("close-form");
        showActiveRun(result, name, launchForm);
        trackForms(token, name, launchForm, result.revision);
      } else {
        showRunResult(result, name);
      }
    } catch (error) {
      setStatus(`${name}: ${error.message}`, true);
      writeScreen(`${name}: ${error.message}`, "error");
    } finally {
      running = false;
      updateUI();
      refreshSession();
    }
  }

  function runMember(entry = selectedEntry(), projectId = project) {
    if (canRun(entry) && projectId !== null) run("/api/run", `${projectId}:${entry.id}`, entry.name, false);
  }

  function runProject() {
    const entry = mainMember();
    if (canRun(entry)) run("/api/project/run", String(project), entry.name, true);
  }

  function runCurrent() {
    const target = currentRunTarget();
    if (target && canRun(target.entry)) {
      if (!target.dirty) runMember(target.entry, target.project);
    } else showDo();
  }

  // Browse window ---------------------------------------------------------------------
  function openBrowse(entry = selectedEntry()) {
    if (!entry?.available || entry.view !== "table") return;
    browseOwner = { project, entry };
    const stem = baseName(entry.name).replace(/\.[^.]*$/, "");
    browseTitle.textContent = stem.charAt(0).toUpperCase() + stem.slice(1).toLowerCase();
    browseTable.replaceChildren();
    showBrowse(0);
  }

  async function showBrowse(start = 0) {
    const owner = browseOwner;
    if (!owner) return;
    browseRequest?.abort();
    browseRequest = new AbortController();
    const { signal } = browseRequest;
    mdi().open(browseWindow, false);
    browsePrevious.disabled = true;
    browseNext.disabled = true;
    status(browseStatus, "Loading records…");
    try {
      const query = new URLSearchParams({ project: owner.project, asset: owner.entry.id });
      const data = await requestJson(`/api/browse?${query}&start=${start}`, { signal });
      if (signal.aborted || browseOwner !== owner) return;
      const [header, ...records] = data.text.slice(0, -1).split("\n").map((line) => line.split("\t"));
      const head = document.createElement("thead");
      const headings = head.insertRow();
      for (const field of header) {
        const cell = element("th", field);
        cell.scope = "col";
        headings.append(cell);
      }
      const body = document.createElement("tbody");
      for (const [record, deleted, ...values] of records) {
        const row = body.insertRow();
        row.dataset.deleted = deleted;
        row.append(element("td", record), element("td", deleted === "true" ? "*" : ""));
        for (const value of values) row.append(element("td", value === "N" ? ".NULL." : value.slice(1)));
      }
      browseTable.replaceChildren(head, body);
      browseStart = data.start;
      browsePrevious.disabled = browseStart === 0;
      browseNext.disabled = browseStart + data.pageSize >= data.total;
      status(browseStatus, data.total
        ? `Record ${browseStart + 1}–${Math.min(browseStart + data.pageSize, data.total)} of ${data.total} · Read-only`
        : "No records");
      browsePrevious.dataset.start = Math.max(0, browseStart - data.pageSize);
      browseNext.dataset.start = browseStart + data.pageSize;
    } catch (error) {
      if (!signal.aborted) status(browseStatus, error.message, true);
    }
  }

  browseWindow.addEventListener("close", () => browseRequest?.abort());
  for (const button of [browsePrevious, browseNext]) {
    button.addEventListener("click", () => showBrowse(Number(button.dataset.start)));
  }

  function showDo() {
    doPicker.replaceChildren(...entries.filter(canRun).map((entry) => new Option(entry.name, entry.id)));
    if (!doPicker.options.length) return;
    const entry = selectedEntry();
    if (canRun(entry)) doPicker.value = entry.id;
    doWindow.showModal();
    doPicker.focus();
  }

  $("do-run").addEventListener("click", () => {
    const chosen = entries.find((entry) => entry.id === Number(doPicker.value));
    if (!chosen || !canRun(chosen)) return;
    doWindow.close();
    selectNode(`file:${chosen.id}`, false);
    runMember(chosen);
  });

  // Data Session window ----------------------------------------------------------------
  // VFP 9 Window → Data Session: aliases of the default session, work-area actions and SET DELETED.
  let session = { deleted: false, selected: null, areas: [] };
  let sessionToken = 0;
  let sessionBusy = false;

  function sessionArea(alias = aliasList.value) {
    return session.areas.find((area) => area.alias === alias) ?? null;
  }

  function sessionTable(area) {
    const path = area?.path?.replaceAll("\\", "/").toLowerCase();
    if (!path) return null;
    return entries.find((entry) => {
      if (!entry.available || entry.view !== "table") return false;
      const name = memberPath(entry).toLowerCase();
      return path === name || path.endsWith(`/${name}`);
    }) ?? null;
  }

  const logical = (value) => (value ? ".T." : ".F.");

  function updateSessionDetails() {
    const area = sessionArea();
    sessionRecord.textContent = area
      ? `Record: ${area.recno}/${area.reccount} · BOF: ${logical(area.bof)} · EOF: ${logical(area.eof)} · Fields: ${area.fields}${area.deleted ? " · Deleted" : ""}`
      : session.areas.length ? "" : "No tables are open.";
    sessionRecord.title = area ? `Work area ${area.area} · ${area.alias}` : "";
    sessionPath.textContent = area?.path ?? "";
    sessionPath.title = sessionPath.textContent;
    const table = sessionTable(area);
    sessionBrowse.disabled = sessionBusy || !table;
    sessionBrowse.title = area && !table ? "Add the table to the open project to browse it." : "";
    sessionCloseArea.disabled = sessionBusy || !area;
    sessionOpen.disabled = sessionDeleted.disabled = sessionBusy;
    aliasList.setAttribute("aria-busy", String(sessionBusy));
  }

  function renderSession(data) {
    session = data;
    aliasList.replaceChildren(...data.areas.map((area) => {
      const option = new Option(area.alias, area.alias);
      option.title = area.path || area.alias;
      return option;
    }));
    aliasList.value = data.areas.some((area) => area.alias === data.selected) ? data.selected : data.areas[0]?.alias ?? "";
    sessionDeleted.checked = data.deleted;
    status(sessionStatus, data.areas.length ? `${data.areas.length} work areas in use.` : "No tables are open.");
    updateSessionDetails();
  }

  async function refreshSession() {
    if (!dataSession.open) return;
    const token = ++sessionToken;
    try {
      const data = await requestJson("/api/data-session");
      if (token === sessionToken && dataSession.open) renderSession(data);
    } catch (error) {
      if (token === sessionToken) status(sessionStatus, error.message, true);
    }
  }

  async function sessionAction(action, argument) {
    if (sessionBusy) return false;
    sessionBusy = true;
    updateSessionDetails();
    const token = ++sessionToken;
    try {
      const data = await post("/api/data-session/action", `${action}\n${argument}`);
      if (token === sessionToken) renderSession(data);
      return true;
    } catch (error) {
      sessionDeleted.checked = session.deleted;
      status(sessionStatus, error.message, true);
      if (action === "open") throw error;
      setStatus(error.message, true);
      return false;
    } finally {
      sessionBusy = false;
      updateSessionDetails();
      updateUI();
    }
  }

  function showDataSession() {
    mdi().open(dataSession, false);
    aliasList.focus({ preventScroll: true });
    refreshSession();
  }

  function hideDataSession() {
    dataSession.close();
  }

  function toggleDataSession() {
    if (dataSession.open) hideDataSession();
    else showDataSession();
  }

  function browseAlias() {
    const table = sessionTable(sessionArea());
    if (table && !sessionBusy) openBrowse(table);
  }

  function showOpenTable() {
    const tables = entries.filter((entry) => entry.available && entry.view === "table").map(memberPath);
    openTableChoices.replaceChildren(...tables.map((path) => new Option(path, path)));
    openTablePath.value = "";
    status(openTableStatus, "Enter a .dbf path relative to the workspace.");
    openTable.showModal();
    openTablePath.focus();
  }

  aliasList.addEventListener("change", () => {
    updateSessionDetails();
    if (aliasList.value && aliasList.value !== session.selected) sessionAction("select", aliasList.value);
  });
  aliasList.addEventListener("dblclick", (event) => {
    if (event.target.closest("option")) browseAlias();
  });
  aliasList.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      browseAlias();
    }
  });
  sessionBrowse.addEventListener("click", browseAlias);
  sessionOpen.addEventListener("click", showOpenTable);
  sessionCloseArea.addEventListener("click", () => {
    if (aliasList.value) sessionAction("close", aliasList.value);
  });
  sessionDeleted.addEventListener("change", () => sessionAction("deleted", sessionDeleted.checked ? "on" : "off"));
  $("data-session-close").addEventListener("click", hideDataSession);
  $("data-session-open-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const path = openTablePath.value.trim();
    if (!path || sessionBusy) return;
    try {
      await sessionAction("open", path);
      openTable.close();
      aliasList.focus();
    } catch (error) {
      status(openTableStatus, error.message, true);
    }
  });

  // Tools → Document View -----------------------------------------------------------------
  // Lists the active document's procedures (Code Editor) or objects and stored methods (Form Designer).
  const CONTROL_ICON = {
    form: "form-scx", label: "ctl-label", textbox: "ctl-textbox", editbox: "ctl-editbox", commandbutton: "ctl-command",
    checkbox: "ctl-checkbox", combobox: "ctl-combo", listbox: "ctl-list", shape: "ctl-shape", container: "ctl-container",
  };
  let documentFrame = 0;
  let documentItems = [];
  let documentSignature = "";
  let documentCurrent = null;

  function documentTarget() {
    const doc = activeDocument();
    const methodOfDesigner = window.codeEditor.method && window.formDesigner.open;
    if (doc === "code" && !methodOfDesigner) return "code";
    if (window.formDesigner.open) return "designer";
    return window.codeEditor.active ? "code" : null;
  }

  function documentModel() {
    const target = documentTarget();
    if (target === "code") {
      const items = window.codeEditor.outline().map((symbol) => ({
        key: `code:${symbol.line}:${symbol.name}`, label: symbol.name, depth: symbol.depth,
        icon: symbol.kind === "class" ? "classlib-vcx" : symbol.kind === "function" ? "event-bolt" : "method-box",
        detail: symbol.kind === "class" ? `${symbol.base ? `AS ${symbol.base} · ` : ""}Line ${symbol.line}` : `Line ${symbol.line}`,
        run: () => window.codeEditor.jumpToLine(symbol.line),
      }));
      return { source: window.codeEditor.title, items, empty: "No procedures, functions or classes." };
    }
    if (target === "designer") {
      const items = [];
      for (const [index, object] of window.formDesigner.objects().entries()) {
        items.push({
          key: `object:${object.row}`, label: object.name, detail: object.class, depth: index ? 1 : 0,
          icon: CONTROL_ICON[object.class.toLowerCase()] ?? "other-file",
          run: () => window.formDesigner.selectRow(object.row),
        });
        for (const method of [...object.methods].sort((a, b) => a.localeCompare(b, undefined, { sensitivity: "base" }))) {
          items.push({
            key: `method:${object.row}:${method}`, label: method, detail: "[User Procedure]", depth: index ? 2 : 1,
            icon: "method-box", run: () => window.formDesigner.openMethodAt(object.row, method),
          });
        }
      }
      return { source: window.formDesigner.member?.name ?? "Form", items, empty: "This form has no objects." };
    }
    return { source: "", items: [], empty: "Open a program or form to list its procedures and methods." };
  }

  function renderDocumentView() {
    documentFrame = 0;
    if (!documentView.open) return;
    const model = documentModel();
    const signature = JSON.stringify([model.source, model.items.map(({ key, label, detail, depth, icon }) => [key, label, detail, depth, icon])]);
    documentSource.textContent = model.source;
    documentSource.title = model.source;
    status(documentStatus, model.items.length ? `${model.items.length} items` : model.empty);
    if (signature === documentSignature) return;
    documentSignature = signature;
    documentItems = model.items;
    // Replacing nodes only when the outline changes keeps a click target stable between pointerdown and click.
    documentList.replaceChildren(...model.items.map((item, index) => {
      const option = element("div", "", "dv-item");
      option.id = `document-item-${index}`;
      option.dataset.index = index;
      option.dataset.key = item.key;
      option.setAttribute("role", "option");
      option.setAttribute("aria-selected", String(item.key === documentCurrent));
      option.setAttribute("aria-label", `${item.label} ${item.detail}`);
      option.style.setProperty("--depth", item.depth);
      option.classList.toggle("dv-user", item.detail === "[User Procedure]");
      option.append(icon(item.icon), element("span", item.label, "dv-name"), element("span", item.detail, "dv-detail"));
      return option;
    }));
    markDocumentItem(documentCurrent, false);
  }

  function scheduleDocumentView() {
    if (documentView.open && !documentFrame) documentFrame = requestAnimationFrame(renderDocumentView);
  }

  function markDocumentItem(key, scroll = true) {
    documentCurrent = key;
    let current = null;
    for (const option of documentList.children) {
      const on = option.dataset.key === key;
      option.setAttribute("aria-selected", String(on));
      if (on) current = option;
    }
    if (current) documentList.setAttribute("aria-activedescendant", current.id);
    else documentList.removeAttribute("aria-activedescendant");
    if (scroll) current?.scrollIntoView({ block: "nearest" });
  }

  function runDocumentItem(option) {
    const item = documentItems[Number(option?.dataset.index)];
    if (!item) return;
    markDocumentItem(item.key);
    item.run();
  }

  function showDocumentView() {
    documentSignature = "";
    mdi().open(documentView, false);
    renderDocumentView();
    documentList.focus({ preventScroll: true });
  }

  function hideDocumentView() {
    documentView.close();
  }

  documentList.addEventListener("click", (event) => runDocumentItem(event.target.closest("[role='option']")));
  documentList.addEventListener("keydown", (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const options = Array.from(documentList.children);
    const index = options.findIndex((option) => option.dataset.key === documentCurrent);
    const step = { ArrowDown: 1, ArrowUp: -1, PageDown: 8, PageUp: -8 }[event.key];
    let next = null;
    if (step) next = Math.max(0, Math.min(options.length - 1, index + step));
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = options.length - 1;
    else if (event.key === "Enter") {
      event.preventDefault();
      runDocumentItem(options[index]);
      return;
    } else return;
    event.preventDefault();
    if (options[next]) markDocumentItem(options[next].dataset.key);
  });
  $("document-view-close").addEventListener("click", hideDocumentView);
  document.addEventListener("heritage-document-change", scheduleDocumentView);
  document.addEventListener("mdi-activate", scheduleDocumentView);

  // Window and document commands -------------------------------------------------------
  function closeWindow(win) {
    switch (win?.id) {
      case "code-editor": window.codeEditor.close(); break;
      case "form-designer": window.formDesigner.close(); break;
      case "designer-properties": window.formDesigner.hideProperties(); break;
      case "command-window": hideCommand(); break;
      case "data-session": hideDataSession(); break;
      case "document-view": hideDocumentView(); break;
      case "project-manager": closeProject(); break;
      default: win?.close();
    }
  }

  function closeActive() {
    const tool = (win) => win.classList.contains("tool-window");
    const current = mdi().active;
    closeWindow(current && !tool(current) ? current : mdi().topmost((win) => !tool(win)) ?? mdi().topmost());
  }

  async function closeAll() {
    if (window.codeEditor.active) {
      window.codeEditor.close();
      if (window.codeEditor.active) return;
    }
    if (window.formDesigner.open) {
      window.formDesigner.close();
      if (window.formDesigner.open) return;
    }
    browseWindow.close();
    hideCommand();
    hideDataSession();
    closeProject();
    trackingRun++;
    clearFormLinks();
    windowControl?.postMessage("close-form");
    try {
      await post("/api/form/close", "1");
    } catch (error) {
      setStatus(error.message, true);
    }
  }

  function saveDocument() {
    const doc = activeDocument();
    if (doc === "code") window.codeEditor.save();
    else if (doc === "designer") window.formDesigner.save();
  }

  function revertDocument() {
    const doc = activeDocument();
    if (doc === "code") window.codeEditor.revert();
    else if (doc === "designer" && window.confirm("Discard unsaved form changes?")) window.formDesigner.discard();
  }

  function windowTitle(win) {
    return $(win.getAttribute("aria-labelledby"))?.textContent ?? win.id;
  }

  const programActions = {
    new() { newFile.showModal(); },
    "project-add"() { showMemberEditor("add"); },
    "project-remove"() { showMemberEditor("remove"); },
    "project-main"() { showMemberEditor("main"); },
    "project-include"() { showMemberEditor("include"); },
    "project-exclude"() { showMemberEditor("exclude"); },
    "project-plan": showBuildPlan,
    "project-new": showNewMember,
    "document-view": showDocumentView,
    "layout-toolbar"() { mdi().toggleToolbar("layout-tools"); },
    "tab-order"() { window.formDesigner.tabOrder(); },
    "designer-delete"() { window.formDesigner.deleteSelected(); },
    ...Object.fromEntries(["align-left", "align-right", "align-top", "align-bottom", "center-horizontal",
      "center-vertical", "same-width", "same-height"].map((action) => [action, () => window.formDesigner.layout(action)])),
    open: showOpen,
    close: closeActive,
    "close-all": closeAll,
    "source-find"() { mdi().activate("code-editor"); window.codeEditor.focusFind(); },
    "source-line"() { mdi().activate("code-editor"); window.codeEditor.focusLine(); },
    "source-members"() { mdi().activate("code-editor"); window.codeEditor.members(); },
    "source-info"() { mdi().activate("code-editor"); window.codeEditor.quickInfo(); },
    "source-bookmark"() { window.codeEditor.bookmark(); },
    save: saveDocument,
    revert: revertDocument,
    exit() { windowControl?.postMessage("quit"); },
    toolbars() { mdi().showToolbars(); },
    do: showDo,
    command: showCommand,
    "command-toggle": toggleCommand,
    "data-session": showDataSession,
    "data-session-toggle": toggleDataSession,
    "code-window"() { window.formDesigner.code(); },
    project: showProject,
    modify: () => modifyMember(),
    "modify-form": () => modifyMember(),
    run: () => runMember(),
    "run-project": runProject,
    "run-current": runCurrent,
    "run-form"() { runMember(window.formDesigner.member, window.formDesigner.project); },
    browse: () => openBrowse(),
    properties() { window.formDesigner.properties(); },
    "properties-toggle"() {
      if (propertiesWindow.open) window.formDesigner.hideProperties();
      else window.formDesigner.properties();
    },
    "toggle-form-controls"() { mdi().toggleToolbar("form-controls"); },
    "window-cascade"() { mdi().cascade(); },
    "window-cycle"() { mdi().cycle(); },
    "window-clear": clearScreen,
  };

  window.menuWorkspace = {
    state() {
      const entry = selectedEntry();
      const doc = activeDocument();
      const designerMember = window.formDesigner.member;
      const open = mdi()?.windows() ?? [];
      return {
        project: project !== null,
        hasMember: entry !== null,
        canSetMain: Boolean(entry?.available && /\.(prg|scx)$/i.test(entry.name) && !entry.main),
        memberExcluded: Boolean(entry?.excluded),
        canExclude: Boolean(entry && !entry.excluded && !entry.main),
        designer: window.formDesigner.open,
        codeEditor: window.codeEditor.active,
        format: window.formDesigner.open || window.codeEditor.active,
        dirty: documentDirty(doc),
        table: entry?.available === true && entry.view === "table",
        browse: browseWindow.open,
        runnableProject: canRun(mainMember()) && !running,
        runnable: canRun(entry) && !running,
        designerRunnable: window.formDesigner.open && !window.formDesigner.dirty && canRun(designerMember) && !running,
        canRunCurrent: canRunCurrent(),
        modifiable: canModify(entry),
        formSelected: Boolean(entry?.view === "form" && canModify(entry)),
        busy: running,
        active: project !== null || open.length > 0,
        windows: open.length > 0,
        hasPrograms: entries.some(canRun),
        canOpen: catalog.projects.length > 0 || Boolean(openProject),
        canCreate: canCreate || Boolean(folderPicker),
        desktop: Boolean(windowControl),
        commandOpen: commandWindow.open,
        dataSessionOpen: dataSession.open,
        propertiesOpen: propertiesWindow.open,
        formControls: Boolean(mdi()?.toolbarVisible("form-controls")),
        layoutToolbar: Boolean(mdi()?.toolbarVisible("layout-tools")),
        documentViewOpen: documentView.open,
        designerIdle: window.formDesigner.open && !window.formDesigner.busy,
        designerControls: window.formDesigner.open && !window.formDesigner.busy && window.formDesigner.controlCount > 0,
        designerSelection: window.formDesigner.open && !window.formDesigner.busy && window.formDesigner.selectionCount > 0,
        designerMultiple: window.formDesigner.open && !window.formDesigner.busy && window.formDesigner.selectionCount > 1,
      };
    },
    activate(name) {
      if (name.startsWith("window:")) mdi().activate(name.slice(7));
      else programActions[name]?.();
    },
    windows() {
      return mdi().windows().map((win) => ({ id: win.id, title: windowTitle(win), active: mdi().active === win }));
    },
  };

  for (const button of document.querySelectorAll("[data-dialog-close]")) {
    button.addEventListener("click", () => button.closest("dialog").close());
  }
  document.addEventListener("mdi-activate", updateUI);

  if (windowControl) {
    document.body.classList.add("desktop");
    const chrome = $("window-chrome");
    chrome.hidden = false;
    chrome.addEventListener("click", (event) => {
      const button = event.target.closest("[data-window]");
      if (button) windowControl.postMessage(button.dataset.window);
    });
    chrome.addEventListener("dblclick", (event) => {
      if (!event.target.closest("button")) windowControl.postMessage("zoom");
    });
  }
  window.projectFormClosed = (address) => {
    if (outputLink.href === address) {
      outputLink.hidden = true;
      outputLink.removeAttribute("href");
    }
    for (const link of otherForms.querySelectorAll("a")) {
      if (link.href === address) link.remove();
    }
    syncFormSession();
  };
  if (openForm) {
    outputLink.addEventListener("click", (event) => {
      event.preventDefault();
      openForm.postMessage(formUrl(outputLink.href));
    });
  }
  loadProjects();
})();
