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
  const projectFilter = $("project-filter");
  const projectFilterCount = $("project-filter-count");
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
  const browseAppend = $("browse-append");
  const browsePrevious = $("browse-previous");
  const browseNext = $("browse-next");
  const databaseCombo = $("database-combo");
  const workspaceDataStatus = $("workspace-data-status");
  const liveFormWindow = $("live-form-window");
  const liveFormTitle = $("live-form-title");
  const liveFormFrame = $("live-form-frame");
  const liveFormPopout = $("live-form-popout");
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
  const projectNameOrder = new Intl.Collator(undefined, { sensitivity: "base" });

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
  const filteredCollapsed = new Set();
  let running = false;
  let commandPending = false;
  const commandHistory = [];
  let historyIndex = 0;
  let commandDraft;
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
    commandHistory.push(text);
    if (commandHistory.length > 100) commandHistory.shift();
    resetCommandHistory();
    if (/^\s*CLEA(?:R)?\s*$/i.test(text)) {
      clearScreen();
      return;
    }
    if (/^\s*SET\s*$/i.test(text)) {
      showDataSession();
      return;
    }
    if (/^\s*BROW(?:SE)?(?:\s+NOWAIT)?\s*$/i.test(text)) {
      const snap = await requestJson("/api/data-session").catch(() => null);
      if (snap?.selected) {
        renderSession(snap);
        openBrowseAlias(snap.selected);
      } else {
        writeScreen("No table is open in the current work area.", "error");
      }
      return;
    }
    if (/^\s*MODI(?:FY)?\s+STRU(?:CTURE)?\s*$/i.test(text)) {
      const snap = await requestJson("/api/data-session").catch(() => null);
      if (snap?.selected) {
        renderSession(snap);
        void openTableDesignerAlias(snap.selected);
      } else {
        writeScreen("No table is open in the current work area.", "error");
      }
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

  function resetCommandHistory() {
    historyIndex = commandHistory.length;
    commandDraft = null;
  }

  function navigateCommandHistory(event) {
    const up = event.key === "ArrowUp";
    if ((!up && event.key !== "ArrowDown") || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const { value, selectionStart: start, selectionEnd: end, selectionDirection: direction, scrollTop, scrollLeft } = commandInput;
    const before = value.slice(0, start);
    const after = value.slice(end);
    const atFirstLine = !before.includes("\n");
    const atLastLine = !after.includes("\n");
    const atEmptyPrompt = before.endsWith("\n") && !after;
    if (!event.altKey && (start !== end || !(up ? atFirstLine || atEmptyPrompt : atLastLine))) return;

    if (!commandHistory.length || (!up && historyIndex === commandHistory.length)) return;
    event.preventDefault();
    const next = historyIndex + (up ? -1 : 1);
    if (next < 0) return;
    if (!commandDraft) commandDraft = { value, start, end, direction, scrollTop, scrollLeft };
    historyIndex = next;
    if (next === commandHistory.length) {
      commandInput.value = commandDraft.value;
      commandInput.setSelectionRange(commandDraft.start, commandDraft.end, commandDraft.direction);
      commandInput.scrollTop = commandDraft.scrollTop;
      commandInput.scrollLeft = commandDraft.scrollLeft;
      resetCommandHistory();
    } else {
      commandInput.value = commandHistory[next];
      const caret = commandInput.value.length;
      commandInput.setSelectionRange(caret, caret);
      commandInput.scrollTop = commandInput.scrollHeight;
    }
  }

  commandInput.addEventListener("input", resetCommandHistory);
  commandInput.addEventListener("keydown", (event) => {
    if (event.isComposing) return;
    if (event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "l") {
      event.preventDefault();
      clearScreen();
      return;
    }
    if (event.key !== "Enter") {
      navigateCommandHistory(event);
      return;
    }
    if (event.shiftKey || event.altKey) return;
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

  function projectFilterText() {
    return projectFilter.value.trim().toLowerCase();
  }

  function treeCollapsed() {
    return projectFilterText() ? filteredCollapsed : collapsed;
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
      item.setAttribute("aria-expanded", String(!treeCollapsed().has(key)));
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

  function kindItem(kind, level, matches, filtering) {
    const files = matches.filter((entry) => kindOf(entry) === kind)
      .sort((a, b) => projectNameOrder.compare(baseName(a.name), baseName(b.name)))
      .map((entry) => fileItem(entry, level + 1));
    return files.length || !filtering ? treeItem(`kind:${kind}`, kind, KIND_ICON[kind], level, files).item : null;
  }

  function categoryItem(group, matches, filtering) {
    const key = `cat:${group.name}`;
    const open = !treeCollapsed().has(key);
    const kinds = group.kinds.map((kind) => kindItem(kind, 2, matches, filtering)).filter(Boolean);
    return kinds.length ? treeItem(key, group.name, open ? "folder-open" : "folder-closed", 1, kinds).item : null;
  }

  function treeItems() {
    return Array.from(tree.querySelectorAll("[role='treeitem']"));
  }

  function visibleItems() {
    return treeItems().filter((item) => !item.parentElement.closest("li[aria-expanded='false']"));
  }

  function renderTree() {
    const query = projectFilterText();
    const filtering = Boolean(query);
    const inCategory = category === "All" ? entries : entries.filter((entry) => KIND_CATEGORY.get(kindOf(entry)) === category);
    const matches = filtering ? inCategory.filter((entry) => entry.name.toLowerCase().includes(query)) : inCategory;
    const roots = category === "All" ? TREE.map((group) => categoryItem(group, matches, filtering))
      : TREE.find((group) => group.name === category).kinds.map((kind) => kindItem(kind, 1, matches, filtering));
    tree.replaceChildren(...roots.filter(Boolean));
    const total = `${inCategory.length} ${inCategory.length === 1 ? "file" : "files"}`;
    const count = filtering ? `${matches.length} of ${total}` : total;
    if (projectFilterCount.textContent !== count) projectFilterCount.textContent = count;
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
    const collapsed = treeCollapsed();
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
    if (!entry?.available) return false;
    if (designerKind(entry)) return true;
    if (!["form", "source"].includes(entry.view)) return false;
    const { editor, busy } = editorFor(entry);
    return !busy || (editor.member?.id === entry.id && editor.project === project);
  }

  function contextAction() {
    const entry = selectedEntry();
    if (!entry) return { label: "Run", enabled: false };
    switch (kindOf(entry)) {
      case "Free Tables":
        return { label: "Browse", enabled: entry.available && entry.view === "table", run: () => openBrowse(entry) };
      case "Reports":
        return { label: "Preview", enabled: canPreview(entry), run: () => openReportPreview(entry),
          title: canPreview(entry) ? undefined : "Only available .frx reports can be previewed." };
      case "Labels":
        return { label: "Preview", enabled: false, title: "Label preview is pending." };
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
    if (["form-designer", "designer-properties", "data-environment-window"].includes(win?.id) && window.formDesigner.open) return "designer";
    const top = mdi()?.topmost((item) => (item.id === "code-editor" && window.codeEditor.active) ||
      (item.id === "form-designer" && window.formDesigner.open));
    return top?.id === "code-editor" ? "code" : top ? "designer" : null;
  }

  function documentDirty(doc = activeDocument()) {
    return doc === "code" ? window.codeEditor.dirty : doc === "designer" ? window.formDesigner.dirty : false;
  }

  function currentRunTarget() {
    if (mdi()?.active === queryWindow && queryState) {
      const { project, entry, loaded, saving } = queryState;
      return { project, entry, dirty: queryDirty() || !loaded || saving || !querySql.value.trim() };
    }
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
    updateQueryControls();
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
    const tool = toolMode();
    workspaceMode.textContent = running ? "Running…"
      : tool ? tool
      : doc === "code" ? (window.codeEditor.dirty ? "Code Editor · Unsaved" : "Code Editor")
      : doc === "designer" ? (window.formDesigner.dirty ? "Form Designer · Unsaved" : "Form Designer")
      : "Ready";
    if (dataSession.open) updateSessionDetails();
    if (debuggerWindow.open) {
      fillDebugPrograms();
      updateDebugControls();
    }
    window.refreshWorkspaceMenus?.();
    projectState?.postMessage({
      open: project !== null,
      runnable: canRun(entry) && !running,
      modifiable: canModify(entry),
      designer: window.formDesigner.open,
      dirty: window.formDesigner.dirty || window.codeEditor.dirty || queryDirty() || Boolean(reportDesign?.dirty),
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
    closeReferences();
    closeClassBrowser();
    setProjectCollapsed(false);
    project = id;
    entries = [];
    projectInfo = null;
    selectedKey = null;
    collapsed.clear();
    filteredCollapsed.clear();
    projectFilter.value = "";
    projectFilterCount.textContent = "";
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

  projectFilter.addEventListener("input", () => {
    filteredCollapsed.clear();
    renderTree();
  });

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
    // Tables keep Browse as the double-click action; Modify opens the Table Designer.
    if (entry.available && entry.view === "table") openBrowse(entry);
    else if (canModify(entry)) modifyMember(entry);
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
    const kind = designerKind(entry);
    if (kind === "table") return void openTableDesigner(entry);
    if (kind === "menu") return void openMenuDesigner(entry);
    if (kind === "class") return void openClassDesigner(entry);
    if (kind === "query") return void openQueryDesigner(entry);
    if (kind === "report") return void openReportDesigner(entry);
    return openMemberEditor(entry);
  }

  async function openMemberEditor(entry, id = project, line = 0) {
    const { editor, win } = editorFor(entry);
    const isCurrent = () => editor.member?.id === entry.id && editor.project === id && !editor.method;
    if (!isCurrent()) {
      if (editor.active || editor.open === true) {
        editor.close();
        if (editor.active || editor.open === true) return false;
      }
      if (entry.view === "source") await editor.open(id, entry, updateUI, updateUI);
      else await editor.show(id, entry, updateUI, updateUI);
    }
    if (!isCurrent()) return false;
    mdi().open(win);
    if (entry.view === "source" && line > 0) editor.jumpToLine(line);
    return true;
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
    const selectedType = newFile.querySelector('input[name="new-file-type"]:checked')?.value ?? "project";
    newFile.close();
    if (selectedType === "project") {
      showCreateProject();
    } else if (project !== null) {
      showNewMember(selectedType);
    } else {
      setStatus("Create or open a project first to add this file type.");
      showCreateProject();
    }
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
  const NEW_KIND = { Programs: "P", Forms: "K", Databases: "d", "Free Tables": "D", Queries: "Q", "Text Files": "T",
    Menus: "M", Reports: "R", "Class Libraries": "V" };
  const NEW_STEM = { P: "program", K: "form", d: "database", D: "table", Q: "query", T: "text", M: "menu", R: "report", V: "classlib" };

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

  function showNewMember(explicitKind = null) {
    if (project === null || creatingMember) return;
    const inferred = explicitKind ?? inferNewKind();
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
      if (match && option.value === "D") {
        void openTableDesigner(match, id);
      }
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

  function closeLiveFormWindow() {
    if (liveFormWindow?.open) liveFormWindow.close();
    if (liveFormFrame) liveFormFrame.src = "about:blank";
  }

  function showLiveFormWindow(url, titleText = "Form") {
    if (!liveFormWindow || !liveFormFrame) return;
    liveFormTitle.textContent = titleText;
    liveFormPopout.href = url;
    if (liveFormFrame.src !== url) liveFormFrame.src = url;
    mdi().open(liveFormWindow, true);
  }

  window.addEventListener("message", (event) => {
    if (event.data?.type === "heritage-form-closed") {
      closeLiveFormWindow();
    } else if (event.data?.type === "heritage-form-meta" && liveFormWindow?.open) {
      if (typeof event.data.title === "string" && event.data.title.trim()) {
        liveFormTitle.textContent = event.data.title.trim();
      }
      const w = Number(event.data.width);
      const h = Number(event.data.height);
      if (Number.isFinite(w) && Number.isFinite(h) && w > 40 && h > 40 && !liveFormWindow.classList.contains("is-maximized")) {
        const titleBar = liveFormWindow.querySelector(".mdi-titlebar");
        const chromeH = (titleBar?.offsetHeight || 28) + 4;
        const stage = liveFormWindow.offsetParent ?? document.documentElement;
        const maxW = Math.max(240, stage.clientWidth - 24);
        const maxH = Math.max(180, stage.clientHeight - 24);
        liveFormWindow.style.width = `${Math.min(maxW, Math.ceil(w) + 4)}px`;
        liveFormWindow.style.height = `${Math.min(maxH, Math.ceil(h) + chromeH)}px`;
      }
    }
  });

  liveFormWindow?.addEventListener("mdi-close", (event) => {
    if (liveFormFrame?.src && liveFormFrame.src !== "about:blank") {
      event.preventDefault();
      liveFormFrame.contentWindow?.postMessage({ type: "heritage-form-request-close" }, "*");
      window.setTimeout(() => {
        if (liveFormWindow?.open && !activeForms.size) closeLiveFormWindow();
      }, 400);
    }
  });

  liveFormWindow?.addEventListener("close", () => {
    if (liveFormFrame) liveFormFrame.src = "about:blank";
  });

  function clearFormLinks() {
    outputLink.hidden = true;
    outputLink.removeAttribute("href");
    otherForms.replaceChildren();
    activeForms.clear();
    clearEvents.hidden = true;
    clearEvents.disabled = false;
    closeLiveFormWindow();
    syncFormSession();
  }

  function formLabel(address) {
    const index = new URL(address).pathname.split("/")[2] ?? "1";
    return `Open form ${index}`;
  }

  function openActiveForms(urls, launchForm, name = "Form") {
    outputLink.hidden = !urls.length;
    if (urls.length) {
      outputLink.href = urls[0];
      outputLink.textContent = urls.length === 1 ? "Open interactive form" : formLabel(urls[0]);
      if (!openForm && (!activeForms.has(urls[0]) || !liveFormWindow?.open)) {
        showLiveFormWindow(urls[0], name);
      }
    } else {
      outputLink.removeAttribute("href");
      closeLiveFormWindow();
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
    openActiveForms(urls, launchForm, name);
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
  let browseMeta = { alias: null, writable: false, total: 0, pageSize: 50 };

  function openBrowse(entry = selectedEntry()) {
    if (!entry?.available || entry.view !== "table") return;
    browseOwner = { kind: "project", project, entry };
    const stem = baseName(entry.name).replace(/\.[^.]*$/, "");
    browseTitle.textContent = stem.charAt(0).toUpperCase() + stem.slice(1).toLowerCase();
    browseTable.replaceChildren();
    showBrowse(0);
  }

  function openBrowseAlias(alias) {
    if (!alias) return;
    browseOwner = { kind: "alias", alias };
    browseTitle.textContent = alias.charAt(0).toUpperCase() + alias.slice(1).toLowerCase();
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
    browseAppend.disabled = true;
    status(browseStatus, "Loading records…");
    try {
      const query = owner.kind === "alias"
        ? new URLSearchParams({ alias: owner.alias })
        : new URLSearchParams({ project: owner.project, asset: owner.entry.id });
      const data = await requestJson(`/api/browse?${query}&start=${start}`, { signal });
      if (signal.aborted || browseOwner !== owner) return;
      browseMeta = {
        alias: data.alias ?? (owner.kind === "alias" ? owner.alias : null),
        writable: Boolean(data.writable && (data.alias || owner.kind === "alias")),
        total: data.total ?? 0,
        pageSize: data.pageSize ?? 50,
      };
      const head = document.createElement("thead");
      const headings = head.insertRow();
      const body = document.createElement("tbody");

      if (Array.isArray(data.fields) && Array.isArray(data.rows)) {
        const delHeader = element("th", "", "browse-del-col");
        delHeader.scope = "col";
        delHeader.title = "Deletion mark";
        headings.append(delHeader);
        for (const field of data.fields) {
          const cell = element("th", field.name);
          cell.scope = "col";
          cell.title = `${field.name} (${field.kind}${field.width ? `(${field.width}${field.decimals ? `,${field.decimals}` : ""})` : ""})`;
          if (["N", "I", "F", "B", "Y"].includes(field.kind)) cell.classList.add("is-numeric");
          headings.append(cell);
        }
        for (const record of data.rows) {
          const row = body.insertRow();
          row.dataset.recno = String(record.recno);
          row.dataset.deleted = String(Boolean(record.deleted));
          const delCell = document.createElement("td");
          delCell.className = "browse-del-col";
          const delBtn = document.createElement("button");
          delBtn.type = "button";
          delBtn.className = "browse-del-toggle";
          delBtn.disabled = !browseMeta.writable;
          delBtn.setAttribute("aria-label", `Toggle delete on record ${record.recno}`);
          delBtn.textContent = record.deleted ? "■" : "";
          delBtn.title = browseMeta.writable ? "Click to mark/unmark record for deletion" : "Read-only";
          delBtn.addEventListener("click", async () => {
            if (!browseMeta.writable || !browseMeta.alias) return;
            try {
              const res = await post("/api/browse/toggle-delete", `${browseMeta.alias}\n${record.recno}`);
              row.dataset.deleted = String(Boolean(res.deleted));
              delBtn.textContent = res.deleted ? "■" : "";
              refreshSession();
            } catch (error) {
              status(browseStatus, error.message, true);
            }
          });
          delCell.append(delBtn);
          row.append(delCell);

          data.fields.forEach((field, index) => {
            const cell = document.createElement("td");
            const isNum = ["N", "I", "F", "B", "Y"].includes(field.kind);
            if (isNum) cell.classList.add("is-numeric");
            const raw = record.values[index];
            const display = raw === null ? ".NULL." : String(raw);
            if (browseMeta.writable) {
              const input = document.createElement("input");
              input.type = "text";
              input.className = isNum ? "browse-cell is-numeric" : "browse-cell";
              input.value = display;
              input.dataset.original = display;
              input.setAttribute("aria-label", `${field.name} row ${record.recno}`);
              input.addEventListener("change", async () => {
                if (!browseMeta.alias || input.value === input.dataset.original) return;
                try {
                  await post("/api/browse/edit", `${browseMeta.alias}\n${record.recno}\n${field.name}\n${input.value}`);
                  input.dataset.original = input.value;
                  status(browseStatus, `Record ${browseStart + 1}–${Math.min(browseStart + data.pageSize, data.total)} of ${data.total} · Saved`);
                  refreshSession();
                } catch (error) {
                  input.value = input.dataset.original;
                  status(browseStatus, error.message, true);
                }
              });
              cell.append(input);
            } else {
              cell.textContent = display;
            }
            row.append(cell);
          });
        }
      } else {
        const [header, ...records] = data.text.slice(0, -1).split("\n").map((line) => line.split("\t"));
        for (const field of header) {
          const cell = element("th", field);
          cell.scope = "col";
          headings.append(cell);
        }
        for (const [record, deleted, ...values] of records) {
          const row = body.insertRow();
          row.dataset.deleted = deleted;
          row.append(element("td", record), element("td", deleted === "true" ? "*" : ""));
          for (const value of values) row.append(element("td", value === "N" ? ".NULL." : value.slice(1)));
        }
      }
      browseTable.replaceChildren(head, body);
      browseStart = data.start;
      browsePrevious.disabled = browseStart === 0;
      browseNext.disabled = browseStart + data.pageSize >= data.total;
      browseAppend.disabled = !browseMeta.writable;
      status(browseStatus, data.total
        ? `Record ${browseStart + 1}–${Math.min(browseStart + data.pageSize, data.total)} of ${data.total}${browseMeta.writable ? "" : " · Read-only"}`
        : browseMeta.writable ? "No records · Click Append (Ctrl+Y) to add one" : "No records");
      browsePrevious.dataset.start = Math.max(0, browseStart - data.pageSize);
      browseNext.dataset.start = browseStart + data.pageSize;
    } catch (error) {
      if (!signal.aborted) status(browseStatus, error.message, true);
    }
  }

  async function appendBrowseRecord() {
    if (!browseMeta.writable || !browseMeta.alias) return;
    browseAppend.disabled = true;
    try {
      const res = await post("/api/browse/append", browseMeta.alias);
      const lastPageStart = Math.floor(Math.max(0, res.recno - 1) / browseMeta.pageSize) * browseMeta.pageSize;
      await showBrowse(lastPageStart);
      refreshSession();
      const addedInput = browseTable.querySelector(`tr[data-recno="${res.recno}"] input.browse-cell`);
      addedInput?.focus();
    } catch (error) {
      status(browseStatus, error.message, true);
      browseAppend.disabled = false;
    }
  }

  browseAppend.addEventListener("click", appendBrowseRecord);
  browseWindow.addEventListener("keydown", (event) => {
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "y") {
      event.preventDefault();
      void appendBrowseRecord();
    }
  });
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
    const dbPart = session.database ? `Database: ${session.database} · ` : "";
    sessionRecord.textContent = area
      ? `${dbPart}Record: ${area.recno}/${area.reccount} · BOF: ${logical(area.bof)} · EOF: ${logical(area.eof)} · Fields: ${area.fields}${area.deleted ? " · Deleted" : ""}`
      : session.areas.length ? "" : `${dbPart}No tables are open.`;
    sessionRecord.title = area ? `Work area ${area.area} · ${area.alias}` : "";
    sessionPath.textContent = area?.path ?? "";
    sessionPath.title = sessionPath.textContent;
    sessionBrowse.disabled = sessionBusy || !area;
    sessionBrowse.title = area ? `Browse ${area.alias}` : "";
    sessionCloseArea.disabled = sessionBusy || !area;
    sessionOpen.disabled = sessionDeleted.disabled = sessionBusy;
    aliasList.setAttribute("aria-busy", String(sessionBusy));
  }

  function syncSessionChrome(data) {
    if (databaseCombo) {
      if (data.database) {
        databaseCombo.replaceChildren(new Option(data.database, data.database));
        databaseCombo.value = data.database;
        databaseCombo.disabled = false;
      } else {
        databaseCombo.replaceChildren(new Option("", ""));
        databaseCombo.disabled = true;
      }
    }
    if (workspaceDataStatus) {
      const selected = data.areas.find((a) => a.alias === data.selected) ?? data.areas[0] ?? null;
      if (selected) {
        const qual = data.database ? `${selected.alias} (${data.database}!${selected.alias})` : selected.alias;
        workspaceDataStatus.textContent = `${qual}  Record: ${selected.recno}/${selected.reccount}  Exclusive`;
      } else if (data.database) {
        workspaceDataStatus.textContent = `Database: ${data.database}`;
      } else {
        workspaceDataStatus.textContent = "";
      }
    }
  }

  function renderSession(data) {
    session = data;
    syncSessionChrome(data);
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
    const token = ++sessionToken;
    try {
      const data = await requestJson("/api/data-session");
      if (token === sessionToken) {
        if (dataSession.open) renderSession(data);
        else {
          session = data;
          syncSessionChrome(data);
        }
      }
    } catch (error) {
      if (token === sessionToken && dataSession.open) status(sessionStatus, error.message, true);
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
    const area = sessionArea();
    if (area && !sessionBusy) openBrowseAlias(area.alias);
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

  // Designers shared helpers ---------------------------------------------------------------
  // Member-specific designers and tools open inside _SCREEN.
  const DESIGNER_KIND = { dbf: "table", mnx: "menu", vcx: "class", qpr: "query", frx: "report" };
  const DESIGNER_TITLES = {
    "table-designer": "Table Designer", "menu-designer": "Menu Designer", "class-designer": "Class Designer",
    "query-designer": "Query Designer", "report-designer": "Report Designer", "report-preview": "Report Preview",
    "code-references": "Code References", "class-browser": "Class Browser", "toolbox-window": "Toolbox",
    "debugger-window": "Debugger",
  };

  function extensionOf(entry) {
    return /\.([^.\\/]+)$/.exec(entry?.name ?? "")?.[1]?.toLowerCase() ?? "";
  }

  function stemOf(name) {
    return baseName(name).replace(/\.[^.]*$/, "");
  }

  function designerKind(entry) {
    return entry?.available ? DESIGNER_KIND[extensionOf(entry)] ?? null : null;
  }

  function canPreview(entry) {
    return Boolean(entry?.available && extensionOf(entry) === "frx");
  }

  function toolMode() {
    const id = mdi()?.active?.id;
    if (!DESIGNER_TITLES[id]) return null;
    if (id === "debugger-window") return debugPaused() ? "Debugger · Paused" : "Debugger";
    return designerDirty() ? `${DESIGNER_TITLES[id]} · Unsaved` : DESIGNER_TITLES[id];
  }

  // Returns null for windows without an editable designer document.
  function designerDirty() {
    const id = mdi()?.active?.id;
    if (id === "table-designer") return Boolean(tableState?.dirty);
    if (id === "menu-designer") return Boolean(menuState?.dirty);
    if (id === "query-designer") return queryDirty();
    if (id === "report-designer") return Boolean(reportDesign?.dirty);
    return null;
  }

  function setBusy(win, busy) {
    win.toggleAttribute("aria-busy", busy);
    for (const control of win.querySelectorAll(".dsg-actions button, .dsg-grid :is(input, select)")) {
      if (busy) {
        control.dataset.wasDisabled = String(control.disabled);
        control.disabled = true;
      } else if (control.dataset.wasDisabled !== undefined) {
        control.disabled = control.dataset.wasDisabled === "true";
        delete control.dataset.wasDisabled;
      }
    }
  }

  // Editable designer grid: one row per field or menu item, a row pointer, and per-cell controls.
  function gridEditor(table, columns, { blank, onEdit, onChange }) {
    const body = table.tBodies[0];
    const grid = { rows: [], current: -1 };

    function controlFor(column, row, index) {
      let input;
      if (column.type === "select") {
        input = document.createElement("select");
        input.className = "win-combo";
        for (const [value, text] of column.options) input.append(new Option(text, value));
        input.value = row[column.key];
      } else {
        input = document.createElement("input");
        if (column.type === "check") {
          input.type = "checkbox";
          input.checked = Boolean(row[column.key]);
        } else {
          input.className = "win-input";
          input.type = column.type === "number" ? "number" : "text";
          if (column.type === "number") {
            input.min = String(column.min ?? 0);
            input.max = String(column.max ?? 254);
            input.step = "1";
            input.inputMode = "numeric";
          }
          if (column.maxLength) input.maxLength = column.maxLength;
          if (column.placeholder) input.placeholder = column.placeholder;
          input.autocomplete = "off";
          input.spellcheck = false;
          input.value = row[column.key] ?? "";
        }
      }
      input.setAttribute("aria-label", `${column.label}, row ${index + 1}`);
      input.dataset.key = column.key;
      input.disabled = Boolean(column.disabled?.(row));
      return input;
    }

    function render(focusKey) {
      body.replaceChildren(...grid.rows.map((row, index) => {
        const tr = document.createElement("tr");
        tr.dataset.index = String(index);
        tr.classList.toggle("is-current", index === grid.current);
        const head = element("th", String(index + 1), "dsg-pointer");
        head.scope = "row";
        tr.append(head);
        for (const column of columns) {
          const cell = element("td", "", `dsg-cell dsg-${column.key}`);
          cell.append(controlFor(column, row, index));
          tr.append(cell);
        }
        return tr;
      }));
      if (focusKey) focusCell(grid.current, focusKey);
    }

    function setCurrent(index) {
      grid.current = index;
      for (const tr of body.rows) tr.classList.toggle("is-current", Number(tr.dataset.index) === index);
    }

    function focusCell(index, key) {
      const target = body.rows[index]?.querySelector(`[data-key="${key}"]`);
      if (!target) return;
      target.focus();
      target.select?.();
    }

    function edit(event) {
      const input = event.target;
      const tr = input.closest("tr");
      const column = columns.find((item) => item.key === input.dataset.key);
      if (!tr || !column) return;
      const row = grid.rows[Number(tr.dataset.index)];
      const value = column.type === "check" ? input.checked : input.value;
      if (row[column.key] === value) return;
      row[column.key] = value;
      if (onEdit?.(row, column.key)) render(column.key);
      onChange();
    }

    body.addEventListener("input", edit);
    body.addEventListener("change", edit);
    body.addEventListener("focusin", (event) => {
      const tr = event.target.closest("tr");
      if (tr) setCurrent(Number(tr.dataset.index));
    });
    body.addEventListener("pointerdown", (event) => {
      const head = event.target.closest(".dsg-pointer");
      if (!head) return;
      event.preventDefault();
      focusCell(Number(head.parentElement.dataset.index), columns[0].key);
    });
    // Up/Down move between rows in the same column, like the VFP 9 designer grids.
    body.addEventListener("keydown", (event) => {
      if (!["ArrowUp", "ArrowDown"].includes(event.key) || event.altKey || event.ctrlKey || event.metaKey) return;
      const input = event.target;
      if (!(input.type === "text" || input.type === "checkbox")) return;
      const index = Number(input.closest("tr")?.dataset.index);
      const next = index + (event.key === "ArrowDown" ? 1 : -1);
      if (next < 0 || next >= grid.rows.length) return;
      event.preventDefault();
      focusCell(next, input.dataset.key);
    });

    return {
      get rows() { return grid.rows; },
      get current() { return grid.current; },
      load(rows) {
        grid.rows = rows;
        grid.current = -1;
        render();
      },
      insert() {
        const at = grid.current < 0 ? grid.rows.length : grid.current;
        grid.rows.splice(at, 0, blank(grid.rows));
        grid.current = at;
        render(columns[0].key);
        onChange();
      },
      remove() {
        if (grid.current < 0 || grid.current >= grid.rows.length) return false;
        grid.rows.splice(grid.current, 1);
        grid.current = Math.min(grid.current, grid.rows.length - 1);
        render(grid.current >= 0 ? columns[0].key : null);
        onChange();
        return true;
      },
      focusCell,
      focus() { focusCell(Math.max(0, grid.current), columns[0].key); },
    };
  }

  function confirmDiscard(owner, message) {
    return !owner?.dirty || window.confirm(message);
  }

  // Table Designer (MODIFY STRUCTURE) ---------------------------------------------------------
  const tableWindow = $("table-designer");
  const tableStatus = $("table-designer-status");
  const tableTabs = [...tableWindow.querySelectorAll("[data-td-tab]")];
  const tableFieldsPanel = $("table-designer-fields-panel");
  const tableIndexesPanel = $("table-designer-indexes-panel");
  const tableMetaPanel = $("table-designer-table-panel");
  const tableMetaList = $("table-designer-meta");
  const FIELD_TYPES = [["C", "Character"], ["N", "Numeric"], ["L", "Logical"], ["D", "Date"], ["T", "DateTime"],
    ["M", "Memo"], ["I", "Integer"], ["Y", "Currency"], ["B", "Double"], ["F", "Float"], ["V", "Varchar"]];
  const INDEX_TYPES = [["Regular", "Regular"], ["Candidate", "Candidate"], ["Unique", "Unique"]];
  const FIXED_WIDTH = { L: 1, D: 8, T: 8, M: 4, I: 4, Y: 8, B: 8 };
  const FIELD_NAME = /^[A-Za-z_][A-Za-z0-9_]{0,9}$/;
  let tableState = null;
  let tableTab = "fields";

  function showTableTab(next) {
    tableTab = next;
    for (const tab of tableTabs) {
      const active = tab.dataset.tdTab === next;
      tab.setAttribute("aria-selected", String(active));
      tab.tabIndex = active ? 0 : -1;
    }
    tableFieldsPanel.hidden = next !== "fields";
    tableIndexesPanel.hidden = next !== "indexes";
    tableMetaPanel.hidden = next !== "table";
    const editableTab = next === "fields" || next === "indexes";
    $("table-designer-insert").disabled = !editableTab || Boolean(tableState?.busy);
    $("table-designer-delete").disabled = !editableTab || Boolean(tableState?.busy);
  }
  for (const tab of tableTabs) {
    tab.addEventListener("click", () => showTableTab(tab.dataset.tdTab));
  }

  function fieldKind(kind) {
    const text = String(kind ?? "").trim();
    const match = FIELD_TYPES.find(([value, label]) => value === text.toUpperCase() || label.toLowerCase() === text.toLowerCase());
    return match?.[0] ?? (text.charAt(0).toUpperCase() || "C");
  }

  const tableGrid = gridEditor($("table-designer-grid"), [
    { key: "name", label: "Name", type: "text", maxLength: 10 },
    { key: "kind", label: "Type", type: "select", options: FIELD_TYPES },
    { key: "width", label: "Width", type: "number", min: 1, max: 254, disabled: (row) => row.kind in FIXED_WIDTH },
    { key: "decimals", label: "Decimal", type: "number", min: 0, max: 18, disabled: (row) => !["N", "F", "B"].includes(row.kind) },
    { key: "nullable", label: "NULL", type: "check" },
  ], {
    blank: () => ({ name: "", kind: "C", width: "10", decimals: "0", nullable: false }),
    onEdit(row, key) {
      if (key !== "kind") return false;
      if (row.kind in FIXED_WIDTH) {
        row.width = String(FIXED_WIDTH[row.kind]);
        row.decimals = row.kind === "Y" ? "4" : row.kind === "B" ? "2" : "0";
      } else {
        const limit = row.kind === "N" || row.kind === "F" ? 20 : 254;
        if (!(Number(row.width) >= 1 && Number(row.width) <= limit)) row.width = "10";
        if (row.kind !== "N" && row.kind !== "F") row.decimals = "0";
      }
      return true;
    },
    onChange() {
      if (!tableState) return;
      tableState.dirty = true;
      describeTable();
      updateUI();
    },
  });

  const tableIndexGrid = gridEditor($("table-designer-indexes"), [
    { key: "name", label: "Name", type: "text", maxLength: 10 },
    { key: "type", label: "Type", type: "select", options: INDEX_TYPES },
    { key: "expression", label: "Expression", type: "text", maxLength: 240 },
    { key: "filter", label: "Filter", type: "text", maxLength: 240 },
    { key: "descending", label: "Desc", type: "check" },
  ], {
    blank: () => ({ name: "", type: "Regular", expression: "", filter: "", descending: false }),
    onChange() {
      if (!tableState) return;
      tableState.dirty = true;
      tableState.indexesDirty = true;
      describeTable();
      updateUI();
    },
  });

  function renderTableMeta(data) {
    if (!tableMetaList) return;
    const pairs = [
      ["Table file", data.path ?? ""],
      ["Records", String(data.recordCount ?? 0)],
      ["Code page", String(data.codePage ?? 1252)],
      ["Memo sidecar (.fpt)", data.hasMemo ? "Yes" : "No"],
      ["Structural index (.cdx)", data.hasCdx ? "Yes" : "No"],
      ["Index tags", String((data.indexes ?? []).length)],
    ];
    tableMetaList.replaceChildren(...pairs.flatMap(([k, v]) => [element("dt", k), element("dd", v)]));
  }

  function describeTable() {
    const rows = tableGrid.rows;
    const nullable = rows.filter((row) => row.nullable).length;
    const length = 1 + rows.reduce((sum, row) => sum + (Number(row.width) || 0), 0) + Math.ceil(nullable / 8);
    status(tableStatus, `Fields: ${rows.length} · Record length: ${length}${tableState?.dirty ? " · Unsaved changes" : ""}`);
  }

  async function openTableDesignerWith(payload, label, key) {
    if (tableState?.busy) return;
    if (tableState && tableWindow.open) {
      if (tableState.key === key) {
        mdi().activate(tableWindow);
        return;
      }
      if (!closeTableDesigner()) return;
    }
    const owner = tableState = { key, name: label, path: "", dirty: false, indexesDirty: false, busy: true };
    $("table-designer-title").textContent = `Table Designer - ${label}`;
    showTableTab("fields");
    tableGrid.load([]);
    tableIndexGrid.load([]);
    renderTableMeta({});
    mdi().open(tableWindow, false);
    setBusy(tableWindow, true);
    status(tableStatus, "Reading the table structure…");
    try {
      const data = await post("/api/table-designer/open", payload);
      if (tableState !== owner) return;
      owner.path = data.path;
      tableGrid.load((data.fields ?? []).map((field) => ({
        name: String(field.name ?? ""), kind: fieldKind(field.kind), width: String(field.width ?? ""),
        decimals: String(field.decimals ?? 0), nullable: Boolean(field.nullable),
      })));
      tableIndexGrid.load((data.indexes ?? []).map((idx) => ({
        name: String(idx.name ?? ""), type: String(idx.type ?? "Regular"),
        expression: String(idx.expression ?? ""), filter: String(idx.filter ?? ""),
        descending: Boolean(idx.descending),
      })));
      renderTableMeta(data);
      describeTable();
    } catch (error) {
      if (tableState === owner) status(tableStatus, error.message, true);
    } finally {
      if (tableState === owner) {
        owner.busy = false;
        setBusy(tableWindow, false);
        showTableTab(tableTab);
        if (owner.path) tableGrid.focus();
      }
      updateUI();
    }
  }

  async function openTableDesigner(entry, id = project) {
    return openTableDesignerWith(`${id}\n${entry.id}`, baseName(entry.name), `proj:${id}:${entry.id}`);
  }

  async function openTableDesignerAlias(alias) {
    return openTableDesignerWith(`alias\n${alias}`, `${alias}.dbf`, `alias:${alias.toUpperCase()}`);
  }

  function tableProblem(rows) {
    if (!rows.length) return { index: -1, message: "A table needs at least one field." };
    const seen = new Set();
    for (const [index, row] of rows.entries()) {
      const name = row.name.trim();
      const where = `Field ${index + 1}`;
      if (!FIELD_NAME.test(name)) return { index, key: "name", message: `${where}: enter a name of up to 10 letters, digits or underscores.` };
      if (seen.has(name.toUpperCase())) return { index, key: "name", message: `${where}: the field name ${name} is already used.` };
      seen.add(name.toUpperCase());
      const width = Number(row.width);
      const limit = row.kind === "N" || row.kind === "F" ? 20 : 254;
      if (!(row.kind in FIXED_WIDTH) && !(Number.isInteger(width) && width >= 1 && width <= limit)) {
        return { index, key: "width", message: `${where}: the width must be from 1 to ${limit}.` };
      }
      const decimals = Number(row.decimals);
      if ((row.kind === "N" || row.kind === "F") && !(Number.isInteger(decimals) && decimals >= 0 && (decimals === 0 || decimals <= width - 2))) {
        return { index, key: "decimals", message: `${where}: decimals must be smaller than the width minus one.` };
      }
    }
    return null;
  }

  function fieldLine(row) {
    const width = FIXED_WIDTH[row.kind] ?? Number(row.width);
    const decimals = ["N", "F", "B", "Y"].includes(row.kind) ? Number(row.decimals) || 0 : 0;
    return [row.name.trim(), row.kind, width, decimals, row.nullable ? "true" : "false"].join("|");
  }

  function indexLine(row) {
    return ["INDEX", row.name.trim(), row.type || "Regular", row.expression.trim(), row.filter.trim(), row.descending ? "true" : "false"].join("|");
  }

  async function saveTableDesigner() {
    const owner = tableState;
    if (!owner || owner.busy || !owner.path) return;
    const problem = tableProblem(tableGrid.rows);
    if (problem) {
      showTableTab("fields");
      status(tableStatus, problem.message, true);
      if (problem.key) tableGrid.focusCell(problem.index, problem.key);
      return;
    }
    const payload = [owner.path, ...tableGrid.rows.map(fieldLine)];
    if (owner.indexesDirty) {
      payload.push("INDEX_SYNC");
      for (const idx of tableIndexGrid.rows) {
        if (idx.name.trim() || idx.expression.trim()) payload.push(indexLine(idx));
      }
    }
    owner.busy = true;
    setBusy(tableWindow, true);
    status(tableStatus, "Saving the table structure…");
    try {
      const data = await post("/api/table-designer/save", payload.join("\n"));
      if (tableState !== owner) return;
      owner.dirty = false;
      owner.indexesDirty = false;
      owner.busy = false;
      setBusy(tableWindow, false);
      closeTableDesigner();
      setStatus(`${baseName(data.path ?? owner.path)} structure saved.`);
    } catch (error) {
      if (tableState === owner) status(tableStatus, error.message, true);
    } finally {
      if (tableState === owner && owner.busy) {
        owner.busy = false;
        setBusy(tableWindow, false);
      }
      updateUI();
    }
  }

  function closeTableDesigner() {
    if (!tableState) {
      tableWindow.close();
      return true;
    }
    if (tableState.busy || !confirmDiscard(tableState, `Discard changes to the structure of ${tableState.name}?`)) return false;
    tableState = null;
    tableWindow.close();
    updateUI();
    return true;
  }

  $("table-designer-ok").addEventListener("click", saveTableDesigner);
  $("table-designer-cancel").addEventListener("click", closeTableDesigner);
  $("table-designer-insert").addEventListener("click", () => {
    if (!tableState || tableState.busy) return;
    if (tableTab === "indexes") tableIndexGrid.insert();
    else if (tableTab === "fields") tableGrid.insert();
  });
  $("table-designer-delete").addEventListener("click", () => {
    if (!tableState || tableState.busy) return;
    if (tableTab === "indexes") tableIndexGrid.remove();
    else if (tableTab === "fields") tableGrid.remove();
  });
  tableWindow.addEventListener("mdi-close", (event) => {
    event.preventDefault();
    closeTableDesigner();
  });

  // Menu Designer (MODIFY MENU) --------------------------------------------------------------
  const menuWindow = $("menu-designer");
  const menuStatus = $("menu-designer-status");
  const MENU_RESULTS = [["Command", "Command"], ["Submenu", "Submenu"], ["Procedure", "Procedure"]];
  let menuState = null;

  function menuResult(kind) {
    const text = String(kind ?? "").trim().toLowerCase();
    return MENU_RESULTS.find(([value]) => value.toLowerCase() === text || (text.startsWith("sub") && value === "Submenu") ||
      (text.startsWith("proc") && value === "Procedure"))?.[0] ?? "Command";
  }

  const menuGrid = gridEditor($("menu-designer-grid"), [
    { key: "prompt", label: "Prompt", type: "text", maxLength: 254, placeholder: "\\<Prompt" },
    { key: "resultKind", label: "Result", type: "select", options: MENU_RESULTS },
    { key: "command", label: "Command", type: "text", maxLength: 254 },
    { key: "shortcut", label: "Shortcut", type: "text", maxLength: 40, placeholder: "CTRL+K" },
  ], {
    blank: () => ({ prompt: "", resultKind: "Command", command: "", shortcut: "" }),
    onChange() {
      if (!menuState) return;
      menuState.dirty = true;
      status(menuStatus, `${menuGrid.rows.length} menu items · Unsaved changes`);
      updateUI();
    },
  });

  function loadMenuItems(items) {
    menuGrid.load((items ?? []).map((item) => ({
      prompt: String(item.prompt ?? ""), resultKind: menuResult(item.resultKind),
      command: String(item.command ?? ""), shortcut: String(item.shortcut ?? ""),
    })));
  }

  function showMenuOutput(mprPath, text) {
    $("menu-designer-mpr").textContent = mprPath ? baseName(mprPath) : "";
    $("menu-designer-code").textContent = limited(text ?? "");
    $("menu-designer-output").hidden = !text;
  }

  async function openMenuDesigner(entry, id = project) {
    if (menuState?.busy) return;
    if (menuState && menuWindow.open) {
      if (menuState.entry.id === entry.id && menuState.project === id) {
        mdi().activate(menuWindow);
        return;
      }
      if (!closeMenuDesigner()) return;
    }
    const owner = menuState = { project: id, entry, path: "", dirty: false, busy: true, loaded: false };
    $("menu-designer-title").textContent = `Menu Designer - ${baseName(entry.name)}`;
    menuGrid.load([]);
    showMenuOutput("", "");
    mdi().open(menuWindow, false);
    setBusy(menuWindow, true);
    status(menuStatus, "Reading the menu…");
    try {
      const data = await post("/api/menu-designer/open", `${id}\n${entry.id}`);
      if (menuState !== owner) return;
      owner.path = data.path;
      owner.loaded = true;
      loadMenuItems(data.items);
      status(menuStatus, menuGrid.rows.length ? `${menuGrid.rows.length} menu items · Generates ${baseName(data.mprPath ?? "")}`
        : "Insert a menu item, then choose Generate….");
    } catch (error) {
      if (menuState === owner) status(menuStatus, error.message, true);
    } finally {
      if (menuState === owner) {
        owner.busy = false;
        setBusy(menuWindow, false);
        if (owner.loaded) (menuGrid.rows.length ? menuGrid.focus() : $("menu-designer-insert").focus());
      }
      updateUI();
    }
  }

  async function generateMenu() {
    const owner = menuState;
    if (!owner || owner.busy || !owner.loaded) return;
    for (const [index, row] of menuGrid.rows.entries()) {
      const bad = ["prompt", "command", "shortcut"].find((key) => /[|\r\n]/.test(row[key]));
      if (bad) {
        status(menuStatus, `Item ${index + 1}: the ${bad} cannot contain a vertical bar.`, true);
        menuGrid.focusCell(index, bad);
        return;
      }
      if (!row.prompt.trim()) {
        status(menuStatus, `Item ${index + 1}: enter a prompt.`, true);
        menuGrid.focusCell(index, "prompt");
        return;
      }
    }
    owner.busy = true;
    setBusy(menuWindow, true);
    status(menuStatus, "Generating the menu program…");
    const lines = menuGrid.rows.map((row) => [row.prompt, row.resultKind, row.command, row.shortcut].join("|"));
    try {
      const data = await post("/api/menu-designer/save", [owner.project, owner.entry.id, ...lines].join("\n"));
      if (menuState !== owner) return;
      owner.dirty = false;
      const current = menuGrid.current;
      loadMenuItems(data.items);
      showMenuOutput(data.mprPath, data.mprText);
      const message = `Generated ${baseName(data.mprPath ?? "menu.mpr")}.`;
      status(menuStatus, message);
      setStatus(message);
      if (current >= 0) menuGrid.focusCell(Math.min(current, menuGrid.rows.length - 1), "prompt");
    } catch (error) {
      if (menuState === owner) status(menuStatus, error.message, true);
    } finally {
      if (menuState === owner) {
        owner.busy = false;
        setBusy(menuWindow, false);
      }
      updateUI();
    }
  }

  function closeMenuDesigner() {
    if (!menuState) {
      menuWindow.close();
      return true;
    }
    if (menuState.busy || !confirmDiscard(menuState, `Discard unsaved changes to ${baseName(menuState.entry.name)}?`)) return false;
    menuState = null;
    menuWindow.close();
    updateUI();
    return true;
  }

  $("menu-designer-insert").addEventListener("click", () => menuState?.loaded && !menuState.busy && menuGrid.insert());
  $("menu-designer-delete").addEventListener("click", () => menuState?.loaded && !menuState.busy && menuGrid.remove());
  $("menu-designer-generate").addEventListener("click", generateMenu);
  $("menu-designer-close").addEventListener("click", closeMenuDesigner);
  menuWindow.addEventListener("mdi-close", (event) => {
    event.preventDefault();
    closeMenuDesigner();
  });

  // Class Designer (MODIFY CLASS) ------------------------------------------------------------
  const classWindow = $("class-designer");
  const classList = $("class-designer-classes");
  const classInfo = $("class-designer-info");
  const classProperties = $("class-designer-properties");
  const classMethods = $("class-designer-methods");
  const classStatus = $("class-designer-status");
  const CLASS_ENDPOINT = "/api/class-designer/method";
  let classState = null;

  function listboxOption(id, label, selected, ...children) {
    const option = element("div", "", "cd-option");
    option.id = id;
    option.setAttribute("role", "option");
    option.setAttribute("aria-selected", String(selected));
    option.setAttribute("aria-label", label);
    option.append(...children);
    return option;
  }

  function currentClass() {
    return classState?.classes[classState.selected] ?? null;
  }

  function renderClasses() {
    const classes = classState?.classes ?? [];
    classList.replaceChildren(...classes.map((item, index) => {
      const parent = item.parentClass || item.base || "";
      return listboxOption(`class-designer-class-${index}`, [item.name, item.base, parent !== item.base ? parent : ""].filter(Boolean).join(" "),
        index === classState.selected, icon("classlib-vcx"), element("span", String(item.name ?? ""), "cd-name"),
        element("span", item.base ?? "", "cd-detail"), element("span", parent !== item.base ? parent : "", "cd-detail cd-parent"));
    }));
    const selected = classList.querySelector("[aria-selected='true']");
    if (selected) classList.setAttribute("aria-activedescendant", selected.id);
    else classList.removeAttribute("aria-activedescendant");
    renderClassDetail();
  }

  function renderClassDetail() {
    const item = currentClass();
    const facts = item ? [["Class", item.name], ["Based on", item.base], ["Parent class", item.parentClass],
      ["Library", item.library || baseName(classState.path || classState.entry.name)]].filter(([, value]) => value) : [];
    classInfo.replaceChildren(...facts.flatMap(([term, value]) => [element("dt", term), element("dd", value)]));
    classProperties.tBodies[0].replaceChildren(...(item?.properties ?? []).map(([name, value]) => {
      const row = document.createElement("tr");
      row.append(element("td", String(name), "pane-key"), element("td", String(value ?? ""), "pane-value"));
      return row;
    }));
    // Stored procedures plus the base class's VFP events and methods, like the Properties window's Methods tab.
    const stored = new Set((item?.methods ?? []).map((name) => String(name).toUpperCase()));
    const names = new Map((item ? window.formDesigner.methodSlots(item.base || item.parentClass) : []).map((name) => [name.toUpperCase(), name]));
    for (const name of item?.methods ?? []) {
      if (!names.has(String(name).toUpperCase())) names.set(String(name).toUpperCase(), String(name));
    }
    const methods = [...names.values()].sort((a, b) => a.localeCompare(b, undefined, { sensitivity: "base" }));
    if (classState && !methods.includes(classState.method)) {
      classState.method = methods.find((name) => stored.has(name.toUpperCase())) ?? methods.find((name) => name === "Init") ?? methods[0] ?? null;
    }
    classMethods.replaceChildren(...methods.map((name, index) => {
      const user = stored.has(name.toUpperCase());
      const option = listboxOption(`class-designer-method-${index}`, name, name === classState.method,
        icon(user ? "method-box" : "event-bolt"), element("span", name, "cd-name"),
        element("span", user ? "[User Procedure]" : "[Default]", "cd-detail"));
      option.classList.toggle("is-user", user);
      return option;
    }));
    const active = classMethods.querySelector("[aria-selected='true']");
    if (active) classMethods.setAttribute("aria-activedescendant", active.id);
    else classMethods.removeAttribute("aria-activedescendant");
    $("class-designer-code").disabled = !classState?.method || classState.busy;
  }

  async function openClassDesigner(entry, id = project, target = null) {
    const indexOfClass = (classes) => classes.findIndex((item) => typeof target === "number"
      ? item.row === target : item.name.toLowerCase() === target?.toLowerCase());
    if (classState?.busy) return;
    if (classState && classWindow.open) {
      if (classState.entry.id === entry.id && classState.project === id) {
        mdi().open(classWindow);
        if (target !== null) selectClass(indexOfClass(classState.classes));
        return;
      }
      if (!closeClassDesigner()) return;
    }
    const owner = classState = { project: id, entry, id: null, path: "", classes: [], selected: -1, method: null, busy: true };
    $("class-designer-title").textContent = `Class Designer - ${baseName(entry.name)}`;
    renderClasses();
    mdi().open(classWindow, false);
    status(classStatus, "Reading the class library…");
    try {
      const data = await post("/api/class-designer/open", `${id}\n${entry.id}`);
      if (classState !== owner) return;
      owner.id = data.id;
      owner.path = data.path ?? "";
      owner.classes = data.classes ?? [];
      owner.selected = owner.classes.length ? Math.max(0, indexOfClass(owner.classes)) : -1;
      status(classStatus, owner.classes.length ? `${owner.classes.length} classes` : "This class library has no classes.");
    } catch (error) {
      if (classState === owner) status(classStatus, error.message, true);
    } finally {
      if (classState === owner) {
        owner.busy = false;
        renderClasses();
        classList.focus({ preventScroll: true });
      }
      updateUI();
    }
  }

  function selectClass(index) {
    if (!classState || index < 0 || index >= classState.classes.length) return;
    classState.selected = index;
    classState.method = null;
    renderClasses();
    classList.querySelector("[aria-selected='true']")?.scrollIntoView({ block: "nearest" });
  }

  // Selection updates the existing options in place so a double-click keeps its target.
  function selectMethod(name) {
    if (!classState) return;
    classState.method = name;
    let active = null;
    for (const option of classMethods.children) {
      const on = option.getAttribute("aria-label") === name;
      option.setAttribute("aria-selected", String(on));
      if (on) active = option;
    }
    if (active) classMethods.setAttribute("aria-activedescendant", active.id);
    else classMethods.removeAttribute("aria-activedescendant");
    active?.scrollIntoView({ block: "nearest" });
    $("class-designer-code").disabled = !name || classState.busy;
  }

  async function openClassMethod(name = classState?.method) {
    const owner = classState;
    const item = currentClass();
    if (!owner || owner.id == null || !item || !name) return;
    const objects = [item, ...owner.classes.filter((other) => other !== item)].map((other) => ({
      name: other.name, class: other.base || other.parentClass || "Custom", methods: other.methods ?? [], row: other.row,
    }));
    await window.codeEditor.openMethod(async () => {
      const result = await post(`${CLASS_ENDPOINT}/open`, `${owner.id}\n${item.row}\n${name}`);
      return { designer: result.id, row: result.row, method: result.method, object: result.className, body: result.body };
    }, {
      key: { designer: owner.id, row: item.row, name }, endpoint: CLASS_ENDPOINT,
      formName: stemOf(owner.entry.name), project: owner.project, member: owner.entry, objects, notify: updateUI,
      onSaved(result) {
        const target = owner.classes.find((other) => other.row === result.row);
        if (target && Array.isArray(result.methods)) target.methods = result.methods;
        if (classState !== owner) return;
        renderClassDetail();
        status(classStatus, `${result.className}.${result.method} saved.`);
      },
    });
    updateUI();
  }

  function ownsClassMethod(owner = classState) {
    const method = window.codeEditor.method;
    return Boolean(owner && method?.endpoint === CLASS_ENDPOINT && method.designer === owner.id);
  }

  function closeClassDesigner() {
    if (!classState) {
      classWindow.close();
      return true;
    }
    if (classState.busy) return false;
    if (ownsClassMethod()) {
      window.codeEditor.close();
      if (window.codeEditor.active) return false;
    }
    classState = null;
    classWindow.close();
    updateUI();
    return true;
  }

  function listboxKeys(list, count, current, move, run) {
    list.addEventListener("keydown", (event) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      const total = count();
      const index = current();
      const step = { ArrowDown: 1, ArrowUp: -1, PageDown: 8, PageUp: -8 }[event.key];
      if (step) move(Math.max(0, Math.min(total - 1, index + step)));
      else if (event.key === "Home") move(0);
      else if (event.key === "End") move(total - 1);
      else if (event.key === "Enter" && run) run();
      else return;
      event.preventDefault();
    });
  }

  classList.addEventListener("click", (event) => {
    const option = event.target.closest("[role='option']");
    if (option) selectClass(Array.from(classList.children).indexOf(option));
  });
  listboxKeys(classList, () => classState?.classes.length ?? 0, () => classState?.selected ?? -1, selectClass, null);
  classMethods.addEventListener("click", (event) => {
    const option = event.target.closest("[role='option']");
    if (option) selectMethod(option.getAttribute("aria-label"));
  });
  classMethods.addEventListener("dblclick", (event) => {
    const option = event.target.closest("[role='option']");
    if (option) openClassMethod(option.getAttribute("aria-label"));
  });
  listboxKeys(classMethods, () => classMethods.childElementCount,
    () => Array.from(classMethods.children).findIndex((option) => option.getAttribute("aria-selected") === "true"),
    (index) => selectMethod(classMethods.children[index]?.getAttribute("aria-label") ?? null), () => openClassMethod());
  $("class-designer-code").addEventListener("click", () => openClassMethod());
  classWindow.addEventListener("mdi-close", (event) => {
    event.preventDefault();
    closeClassDesigner();
  });

  // Debugger (Tools → Debugger): Trace, Locals, Watch, Call Stack and Debug Output panes --------
  const debuggerWindow = $("debugger-window");
  const debuggerProgram = $("debugger-program");
  const debuggerStart = $("debugger-start");
  const traceList = $("debugger-trace");
  const debugStatus = $("debugger-status");
  const watchInput = $("debugger-watch-input");
  const debugButtons = Array.from(debuggerWindow.querySelectorAll("[data-debug-action]"));
  const pendingBreakpoints = new Map();
  let debug = null;
  let debugBusy = false;
  let programSignature = "";

  function debugPaused() {
    return debug?.snapshot?.status === "paused";
  }

  function debugKey(projectId, memberId) {
    return `${projectId}:${memberId}`;
  }

  function breakpointSet() {
    if (!debug) return new Set();
    const key = debugKey(debug.project, debug.entry.id);
    if (!pendingBreakpoints.has(key)) pendingBreakpoints.set(key, new Set());
    return pendingBreakpoints.get(key);
  }

  function fillDebugPrograms(prefer = null) {
    const programs = entries.filter((entry) => entry.available && /\.prg$/i.test(entry.name));
    const signature = `${project}|${programs.map((entry) => `${entry.id}:${entry.name}`).join("|")}`;
    if (signature !== programSignature) {
      programSignature = signature;
      const previous = debuggerProgram.value;
      debuggerProgram.replaceChildren(...programs.map((entry) => {
        const option = new Option(baseName(entry.name), entry.id);
        option.title = memberPath(entry);
        return option;
      }));
      if (programs.some((entry) => String(entry.id) === previous)) debuggerProgram.value = previous;
      else if (programs.length) debuggerProgram.value = String((programs.find((entry) => entry.main) ?? programs[0]).id);
    }
    if (prefer && programs.includes(prefer)) debuggerProgram.value = String(prefer.id);
  }

  function updateDebugControls() {
    const paused = debugPaused();
    // Requests in flight are ignored rather than disabling controls, so keyboard focus stays put while stepping.
    debuggerStart.disabled = project === null || !debuggerProgram.options.length;
    debuggerProgram.disabled = debugBusy || !debuggerProgram.options.length;
    for (const button of debugButtons) button.disabled = !paused;
    watchInput.disabled = $("debugger-watch-add").disabled = !paused;
    debuggerWindow.toggleAttribute("aria-busy", debugBusy);
    debuggerWindow.classList.toggle("is-paused", paused);
  }

  function rowOf(...cells) {
    const row = document.createElement("tr");
    for (const cell of cells) row.append(cell instanceof Node ? cell : element("td", String(cell ?? ""), ""));
    return row;
  }

  function emptyRow(table, message) {
    const cell = element("td", message, "pane-empty");
    cell.colSpan = table.tHead.rows[0].cells.length;
    return rowOf(cell);
  }

  function renderTrace(snapshot) {
    const lines = snapshot?.sourceLines ?? [];
    const breakpoints = breakpointSet();
    const active = snapshot?.status === "paused" ? Number(snapshot.line) : null;
    $("debugger-trace-file").textContent = snapshot?.file ? baseName(snapshot.file) : debug ? baseName(debug.entry.name) : "";
    traceList.dataset.empty = debug ? (debugBusy ? "Loading…" : "No source is available.") : "Choose a program and click Start.";
    traceList.replaceChildren(...lines.map((text, index) => {
      const number = index + 1;
      const line = element("li", "", "dbg-line");
      line.dataset.line = String(number);
      const gutter = element("button", "", "dbg-gutter");
      gutter.type = "button";
      gutter.tabIndex = -1;
      gutter.setAttribute("aria-label", `Breakpoint at line ${number}`);
      gutter.setAttribute("aria-pressed", String(breakpoints.has(number)));
      gutter.append(icon("breakpoint", "dbg-bp"), icon("trace-arrow", "dbg-arrow"));
      line.classList.toggle("has-breakpoint", breakpoints.has(number));
      if (number === active) {
        line.classList.add("is-current");
        line.setAttribute("aria-current", "step");
      }
      line.append(gutter, element("span", String(number), "dbg-lineno"), element("code", String(text ?? "").replaceAll("\t", "    "), "dbg-src"));
      return line;
    }));
    traceList.querySelector(".is-current")?.scrollIntoView({ block: "nearest" });
  }

  function renderDebugger() {
    const snapshot = debug?.snapshot ?? null;
    renderTrace(snapshot);
    const locals = $("debugger-locals");
    const watch = $("debugger-watch");
    const stack = $("debugger-stack");
    const localRows = snapshot?.locals ?? [];
    locals.tBodies[0].replaceChildren(...(localRows.length ? localRows.map((item) =>
      rowOf(element("td", String(item.name ?? ""), "pane-key"), element("td", String(item.value ?? ""), "pane-value"),
        element("td", String(item.kind ?? ""), "pane-kind")))
      : [emptyRow(locals, snapshot ? "No variables in scope." : "")]));
    const watchRows = snapshot?.watches ?? [];
    watch.tBodies[0].replaceChildren(...(watchRows.length ? watchRows.map((item) => {
      const remove = element("button", "", "caption-button dbg-remove");
      remove.type = "button";
      remove.dataset.expr = item.expr;
      remove.setAttribute("aria-label", `Remove watch ${item.expr}`);
      remove.append(icon("close-x"));
      const cell = element("td", "", "pane-action");
      cell.append(remove);
      return rowOf(element("td", String(item.expr ?? ""), "pane-key"), element("td", String(item.value ?? ""), "pane-value"), cell);
    }) : [emptyRow(watch, debugPaused() ? "Type an expression and choose Add." : "")]));
    const frames = snapshot?.stack ?? [];
    const current = frames.findIndex((frame) => Number(frame.line) === Number(snapshot?.line) &&
      baseName(frame.file ?? "").toLowerCase() === baseName(snapshot?.file ?? "").toLowerCase());
    stack.tBodies[0].replaceChildren(...(frames.length ? frames.map((frame, index) => {
      const marker = element("td", "", "pane-marker");
      if (index === (current < 0 ? 0 : current) && debugPaused()) marker.append(icon("trace-arrow"));
      return rowOf(marker, element("td", String(frame.routine ?? ""), "pane-key"), element("td", baseName(frame.file ?? ""), ""),
        element("td", String(frame.line ?? ""), "pane-number"));
    }) : [emptyRow(stack, "")]));
    $("debugger-output").textContent = limited(snapshot?.output ?? "");
    if (debug?.cancelled) status(debugStatus, "Cancelled");
    else if (!snapshot) status(debugStatus, debug ? "Starting…" : project === null ? "Open a project to debug its programs."
      : "Choose a program and click Start.");
    else if (snapshot.status === "paused") status(debugStatus, `Paused at line ${snapshot.line}`);
    else if (snapshot.status === "finished") status(debugStatus, "Finished");
    else status(debugStatus, snapshot.error || "The program stopped with an error.", true);
    updateDebugControls();
  }

  async function debugRequest(url, body, owner) {
    debugBusy = true;
    updateDebugControls();
    try {
      const snapshot = await post(url, body);
      if (debug !== owner) return null;
      // A finished or cancelled session may omit its source; the Trace keeps the last listing for breakpoints.
      if (!snapshot.sourceLines?.length && owner.snapshot?.sourceLines?.length) snapshot.sourceLines = owner.snapshot.sourceLines;
      owner.snapshot = snapshot;
      if (Array.isArray(snapshot.breakpoints)) {
        pendingBreakpoints.set(debugKey(owner.project, owner.entry.id), new Set(snapshot.breakpoints.map(Number)));
      }
      return snapshot;
    } catch (error) {
      if (debug === owner) owner.failure = error.message;
      return null;
    } finally {
      debugBusy = false;
      if (debug === owner) {
        renderDebugger();
        if (owner.failure) status(debugStatus, owner.failure, true);
        owner.failure = null;
      }
      updateUI();
    }
  }

  function cancelSession(owner) {
    if (owner?.snapshot?.status === "paused" && owner.snapshot.sessionId != null) {
      post("/api/debugger/step", `${owner.snapshot.sessionId}\ncancel`).catch(() => {});
    }
  }

  async function debugStart() {
    const entry = entries.find((item) => String(item.id) === debuggerProgram.value);
    if (!entry || debugBusy || project === null) return;
    cancelSession(debug);
    const previous = debug;
    const owner = debug = { project, entry, snapshot: null, cancelled: false };
    if (previous && debugKey(previous.project, previous.entry.id) !== debugKey(project, entry.id)) watchInput.value = "";
    const breakpoints = [...breakpointSet()].sort((a, b) => a - b).join(",");
    renderDebugger();
    status(debugStatus, `Starting ${baseName(entry.name)}…`);
    await debugRequest("/api/debugger/start", `${project}\n${entry.id}\n${breakpoints}`, owner);
  }

  async function debugStep(action) {
    const owner = debug;
    if (!owner || debugBusy || owner.snapshot?.sessionId == null || !debugPaused()) return;
    const snapshot = await debugRequest("/api/debugger/step", `${owner.snapshot.sessionId}\n${action}`, owner);
    if (action === "cancel" && snapshot && debug === owner && snapshot.status !== "error") {
      owner.cancelled = true;
      renderDebugger();
    }
    if (snapshot && action.startsWith("watch-add:")) watchInput.value = "";
  }

  async function toggleBreakpoint(line) {
    if (!debug || !Number.isInteger(line) || line < 1) return;
    if (debugPaused()) {
      await debugStep(`toggle-bp:${line}`);
      return;
    }
    const breakpoints = breakpointSet();
    if (breakpoints.has(line)) breakpoints.delete(line);
    else breakpoints.add(line);
    renderTrace(debug.snapshot);
  }

  function showDebugger() {
    const entry = selectedEntry();
    fillDebugPrograms(entry && /\.prg$/i.test(entry.name) ? entry : null);
    mdi().open(debuggerWindow, false);
    renderDebugger();
    (debugPaused() ? $("debugger-over") : debuggerStart.disabled ? debuggerProgram : debuggerStart).focus({ preventScroll: true });
    updateUI();
  }

  function closeDebugger() {
    cancelSession(debug);
    if (debug?.snapshot?.status === "paused") debug.cancelled = true;
    debuggerWindow.close();
    updateUI();
    return true;
  }

  debuggerStart.addEventListener("click", debugStart);
  for (const button of debugButtons) button.addEventListener("click", () => debugStep(button.dataset.debugAction));
  debuggerProgram.addEventListener("change", () => {
    if (!debugPaused() && debug?.entry.id !== Number(debuggerProgram.value)) {
      debug = null;
      renderDebugger();
    }
  });
  traceList.addEventListener("click", (event) => {
    const gutter = event.target.closest(".dbg-gutter");
    if (gutter) toggleBreakpoint(Number(gutter.closest("[data-line]").dataset.line));
  });
  traceList.addEventListener("dblclick", (event) => {
    const line = event.target.closest("[data-line]");
    if (line && !event.target.closest(".dbg-gutter")) toggleBreakpoint(Number(line.dataset.line));
  });
  $("debugger-watch-form").addEventListener("submit", (event) => {
    event.preventDefault();
    const expression = watchInput.value.trim();
    if (expression) debugStep(`watch-add:${expression}`);
  });
  $("debugger-watch").addEventListener("click", (event) => {
    const button = event.target.closest(".dbg-remove");
    if (button) debugStep(`watch-remove:${button.dataset.expr}`);
  });
  debuggerWindow.addEventListener("keydown", (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.isComposing) return;
    if (event.key === "F9") {
      event.preventDefault();
      toggleBreakpoint(Number(debug?.snapshot?.line));
      return;
    }
    const action = { F5: "resume", F6: "over", F8: "into" }[event.key];
    if (!action) return;
    event.preventDefault();
    if (action === "resume" && !debugPaused()) debugStart();
    else debugStep(action);
  });
  debuggerWindow.addEventListener("mdi-close", (event) => {
    event.preventDefault();
    closeDebugger();
  });

  // Query Designer --------------------------------------------------------------
  const queryWindow = $("query-designer");
  const queryCriteria = $("query-designer-criteria");
  const querySql = $("query-designer-sql");
  const queryStatus = $("query-designer-status");
  let queryState = null;

  function queryDirty() {
    return Boolean(queryState?.loaded && querySql.value !== queryState.source);
  }

  function updateQueryControls() {
    const ready = Boolean(queryState?.loaded && !queryState.saving);
    queryCriteria.disabled = !ready || !queryState.parts;
    querySql.disabled = !ready;
    $("query-designer-save").disabled = !ready || !queryDirty() || !querySql.value.trim();
    $("query-designer-run").disabled = !ready || queryDirty() || !querySql.value.trim() || running;
  }

  // Only map statements the criteria can represent. Quoted values and nested
  // expressions may contain clause keywords, so only inspect top-level tokens.
  function queryParts(source) {
    const prefix = source.match(/^(?:[ \t]*(?:(?:\*|&&|--|NOTE\b)[^\n]*)?\r?\n)*/i)[0];
    const sql = source.slice(prefix.length).trim();
    const parts = { prefix, tables: "", fields: "", filter: "", orderBy: "", into: "", distinct: false };
    if (!sql) return parts;
    const select = sql.match(/^SELECT\b(?:\s+DISTINCT\b)?/i);
    if (!select) return null;
    parts.distinct = /DISTINCT$/i.test(select[0]);
    const tokens = /'(?:[^']|'')*'|"(?:[^"]|"")*"|\[[^\]]*\]|\{[^}]*\}|&&|--|[A-Za-z_][\w]*|[().;'"[\]]/g;
    tokens.lastIndex = select[0].length;
    let depth = 0;
    let start = tokens.lastIndex;
    let clause = "fields";
    let end = sql.length;
    const clauseNames = { FROM: "tables", WHERE: "filter", ORDER: "orderBy", INTO: "into" };
    const clauseOrder = Object.values(clauseNames);
    const read = (stop) => sql.slice(start, stop).replace(/[ \t]*;[ \t]*\r?\n[ \t]*/g, " ").trim();
    if (/^\s+(?:TOP|ALL)\b/i.test(sql.slice(start))) return null;
    for (const token of sql.matchAll(tokens)) {
      const word = token[0].toUpperCase();
      if (word === "&&" || word === "--" || /^['"\[\]]$/.test(word)) return null;
      if (word === "(") depth++;
      if (word === ")") depth--;
      if (depth < 0) return null;
      if (depth || sql[token.index - 1] === "." || sql[token.index + word.length] === ".") continue;
      if (word === ";") {
        const rest = sql.slice(token.index + 1);
        if (!rest.trim()) {
          end = token.index;
          break;
        }
        if (/^[ \t]*\r?\n/.test(rest)) continue;
        return null;
      }
      if (token.index < start) continue;
      if (["GROUP", "HAVING", "UNION"].includes(word)) return null;
      const next = Object.hasOwn(clauseNames, word) ? clauseNames[word] : "";
      if (!next) continue;
      const stop = token.index + word.length;
      const by = word === "ORDER" ? sql.slice(stop).match(/^\s+BY\b/i) : null;
      if (word === "ORDER" && !by) continue;
      if (clauseOrder.indexOf(next) <= clauseOrder.indexOf(clause)) return null;
      parts[clause] = read(token.index);
      clause = next;
      start = stop + (by?.[0].length ?? 0);
    }
    if (depth !== 0) return null;
    parts[clause] = read(end);
    return parts;
  }

  function showQueryParts(fallback = {}) {
    const display = queryState.parts ?? fallback;
    for (const control of queryCriteria.elements) {
      const value = display[control.name];
      if (control.type === "checkbox") control.checked = Boolean(value);
      else control.value = Array.isArray(value) ? value.join(", ") : value ?? "";
    }
  }

  function queryChanged() {
    status(queryStatus, queryState.parts
      ? (queryDirty() ? "Unsaved changes." : "")
      : "Edit this statement in SQL Preview.");
    updateUI();
  }

  function loadQuery(data) {
    querySql.value = data.source;
    queryState.source = querySql.value;
    queryState.baseline = data;
    queryState.parts = queryParts(querySql.value);
    queryState.loaded = true;
    showQueryParts(data);
  }

  async function openQueryDesigner(entry, id = project) {
    if (queryState?.entry.id === entry.id && queryState.project === id && (queryState.loaded || queryWindow.hasAttribute("aria-busy"))) {
      mdi().open(queryWindow);
      return;
    }
    if (!closeQueryDesigner()) return;
    const owner = queryState = { project: id, entry, loaded: false, saving: false, source: "", parts: null };
    $("query-designer-title").textContent = `Query Designer - ${baseName(entry.name)}`;
    querySql.value = "";
    showQueryParts();
    status(queryStatus, "Reading query…");
    queryWindow.setAttribute("aria-busy", "true");
    mdi().open(queryWindow, false);
    try {
      const data = await post("/api/query-designer/open", `${id}\n${entry.id}`);
      if (queryState !== owner) return;
      loadQuery(data);
      queryChanged();
      if (mdi().active === queryWindow) (owner.parts ? queryCriteria.elements.tables : querySql).focus({ preventScroll: true });
    } catch (error) {
      if (queryState === owner) status(queryStatus, error.message, true);
    } finally {
      if (queryState === owner) queryWindow.removeAttribute("aria-busy");
    }
  }

  function closeQueryDesigner() {
    if (queryState?.saving || (queryDirty() && !window.confirm("Discard unsaved query changes?"))) return false;
    queryState = null;
    queryWindow.removeAttribute("aria-busy");
    if (queryWindow.open) queryWindow.close();
    return true;
  }

  async function saveQueryDesigner() {
    const owner = queryState;
    if ($("query-designer-save").disabled) return false;
    owner.saving = true;
    queryWindow.setAttribute("aria-busy", "true");
    updateUI();
    status(queryStatus, "Saving query…");
    try {
      const data = await post("/api/query-designer/save", `${owner.project}\n${owner.entry.id}\n${querySql.value}`);
      loadQuery(data);
      status(queryStatus, "Query saved.");
      return true;
    } catch (error) {
      status(queryStatus, error.message, true);
      return false;
    } finally {
      owner.saving = false;
      queryWindow.removeAttribute("aria-busy");
      updateUI();
    }
  }

  queryCriteria.addEventListener("input", (event) => {
    const parts = queryState?.parts;
    if (!parts || queryCriteria.disabled) return;
    const { name, type, value, checked } = event.target;
    parts[name] = type === "checkbox" ? checked : value;
    const lines = [`SELECT ${parts.distinct ? "DISTINCT " : ""}${parts.fields.trim() || "*"}`];
    if (parts.tables.trim()) lines.push(`FROM ${parts.tables.trim()}`);
    if (parts.filter.trim()) lines.push(`WHERE ${parts.filter.trim()}`);
    if (parts.orderBy.trim()) lines.push(`ORDER BY ${parts.orderBy.trim()}`);
    if (parts.into.trim()) lines.push(`INTO ${parts.into.trim()}`);
    querySql.value = parts.prefix + lines.join(" ;\n");
    queryChanged();
  });
  querySql.addEventListener("input", () => {
    if (!queryState?.loaded || queryState.saving) return;
    queryState.parts = queryParts(querySql.value);
    showQueryParts();
    queryChanged();
  });
  $("query-designer-save").addEventListener("click", saveQueryDesigner);
  $("query-designer-run").addEventListener("click", () => runMember(queryState.entry, queryState.project));

  // Report Designer -------------------------------------------------------------
  const reportDesignWindow = $("report-designer");
  const reportCanvas = $("report-designer-canvas");
  const reportInspector = $("report-designer-inspector");
  const reportDesignStatus = $("report-designer-status");
  const reportBands = new Map([
    ["title", "Title"], ["pageHeader", "Page Header"], ["detail", "Detail"],
    ["pageFooter", "Page Footer"], ["summary", "Summary"],
  ]);
  let reportDesign = null;
  reportInspector.elements.band.replaceChildren(...Array.from(reportBands, ([kind, name]) => new Option(name, kind)));

  function renderReportCanvas() {
    const owner = reportDesign;
    if (!owner?.loaded) {
      reportCanvas.replaceChildren();
      return;
    }
    const { items, bands, scale, selected } = owner;
    const width = items.reduce((extent, item) => Math.max(extent, (item.x + item.width) * scale), 360);
    reportCanvas.style.width = `${Math.min(100000, width)}px`;
    reportCanvas.replaceChildren(...Array.from(reportBands, ([kind, title]) => {
      const section = element("section", "", "report-band");
      section.dataset.band = kind;
      const bandItems = items.filter((item) => item.band === kind);
      const height = bandItems.reduce((extent, item) => Math.max(extent, item.y + item.height), bands.get(kind) ?? 0);
      const surface = element("div", "", "report-band-surface");
      surface.style.height = `${Math.min(100000, Math.max(24, height * scale))}px`;
      for (const item of bandItems) {
        const label = item.kind === "label" ? item.expr.replace(/^(["'])(.*)\1$/, "$2") : item.expr;
        const button = element("button", item.kind === "line" ? "" : label, `report-item report-item-${item.kind}`);
        button.type = "button";
        button.setAttribute("aria-label", `${item.kind} ${label}`.trim());
        button.setAttribute("aria-pressed", String(item === selected));
        button.disabled = owner.saving;
        button.style.left = `${item.x * scale}px`;
        button.style.top = `${item.y * scale}px`;
        button.style.width = `${Math.max(8, item.width * scale)}px`;
        button.style.height = `${Math.max(item.kind === "line" ? 8 : 16, item.height * scale)}px`;
        button.addEventListener("click", () => {
          if (owner.saving) return;
          owner.selected = item;
          reportCanvas.querySelector('[aria-pressed="true"]')?.setAttribute("aria-pressed", "false");
          button.setAttribute("aria-pressed", "true");
          showReportInspector();
        });
        surface.append(button);
      }
      section.append(surface, element("h3", title, "report-band-caption"));
      return section;
    }));
  }

  function showReportInspector() {
    const selected = reportDesign?.selected;
    for (const control of reportInspector.elements) control.value = selected?.[control.name] ?? "";
    updateReportControls();
  }

  function updateReportControls() {
    const ready = Boolean(reportDesign?.loaded && !reportDesign.saving);
    const editable = ready && Boolean(reportDesign.selected);
    reportInspector.disabled = !editable;
    $("report-designer-add-label").disabled = !ready;
    $("report-designer-add-field").disabled = !ready;
    $("report-designer-delete").disabled = !editable;
    $("report-designer-save").disabled = !ready || !reportDesign.dirty;
    $("report-designer-preview").disabled = !ready;
  }

  function loadReportDesign(data, previous) {
    const owner = reportDesign;
    owner.bands = new Map(data.bands.map((band) => [band.kind, band.height]));
    owner.items = data.items.map((item) => ({ ...item }));
    owner.scale ??= 360 / owner.items.reduce((extent, item) => Math.max(extent, item.x + item.width), 6000);
    owner.selected = previous ? owner.items.filter((item) => item.band === previous.band)[previous.index] ?? null : null;
    owner.loaded = true;
    owner.dirty = false;
    owner.baseline = data;
    showReportInspector();
    renderReportCanvas();
  }

  async function openReportDesigner(entry, id = project) {
    if (reportDesign?.entry.id === entry.id && reportDesign.project === id &&
        (reportDesign.loaded || reportDesignWindow.hasAttribute("aria-busy"))) {
      mdi().open(reportDesignWindow);
      return;
    }
    if (!closeReportDesigner()) return;
    const owner = reportDesign = { project: id, entry, loaded: false, saving: false, selected: null, dirty: false };
    $("report-designer-title").textContent = `Report Designer - ${baseName(entry.name)}`;
    renderReportCanvas();
    showReportInspector();
    status(reportDesignStatus, "Reading report…");
    reportDesignWindow.setAttribute("aria-busy", "true");
    mdi().open(reportDesignWindow, false);
    try {
      const data = await post("/api/report-designer/open", `${id}\n${entry.id}`);
      if (reportDesign !== owner) return;
      loadReportDesign(data);
      status(reportDesignStatus, "");
    } catch (error) {
      if (reportDesign === owner) status(reportDesignStatus, error.message, true);
    } finally {
      if (reportDesign === owner) reportDesignWindow.removeAttribute("aria-busy");
    }
  }

  function closeReportDesigner() {
    if (reportDesign?.saving || (reportDesign?.dirty && !window.confirm("Discard unsaved report changes?"))) return false;
    reportDesign = null;
    reportDesignWindow.removeAttribute("aria-busy");
    if (reportDesignWindow.open) reportDesignWindow.close();
    return true;
  }

  function reportChanged() {
    reportDesign.dirty = true;
    status(reportDesignStatus, "Unsaved changes.");
    renderReportCanvas();
    updateReportControls();
    updateUI();
  }

  function addReportItem(kind) {
    const owner = reportDesign;
    const band = owner.selected?.band ?? "detail";
    const y = owner.items.filter((item) => item.band === band)
      .reduce((end, item) => Math.max(end, item.y + item.height), 0);
    const item = {
      band, kind, expr: kind === "label" ? '"Label"' : "0",
      x: 0, y, width: Math.round(100 / owner.scale), height: Math.round(18 / owner.scale),
    };
    owner.items.push(item);
    owner.selected = item;
    showReportInspector();
    reportChanged();
    reportInspector.elements.expr.focus();
  }

  async function saveReportDesigner() {
    const owner = reportDesign;
    if (!owner?.loaded || owner.saving || !owner.dirty) return;
    if (!Array.from(reportInspector.elements).every((control) => control.reportValidity())) return;
    if (owner.items.some(({ expr }) => /[\t\r\n]/.test(expr))) {
      status(reportDesignStatus, "Expressions must fit on one line and contain no tabs.", true);
      return;
    }
    const items = owner.items.map(({ band, kind, expr, x, y, width, height }) =>
      [band, kind, expr, x, y, width, height].join("\t"));
    const band = owner.selected?.band;
    const previous = band ? { band, index: owner.items.filter((item) => item.band === band).indexOf(owner.selected) } : null;
    owner.saving = true;
    reportDesignWindow.setAttribute("aria-busy", "true");
    updateReportControls();
    updateUI();
    status(reportDesignStatus, "Saving report…");
    try {
      const data = await post("/api/report-designer/save", `${owner.project}\n${owner.entry.id}\n${items.join("\n")}`);
      loadReportDesign(data, previous);
      status(reportDesignStatus, "Report saved.");
    } catch (error) {
      status(reportDesignStatus, error.message, true);
    } finally {
      owner.saving = false;
      reportDesignWindow.removeAttribute("aria-busy");
      updateReportControls();
      renderReportCanvas();
      updateUI();
    }
  }

  reportInspector.addEventListener("input", (event) => {
    const owner = reportDesign;
    const control = event.target;
    if (!owner?.selected || owner.saving || !control.checkValidity()) return;
    owner.selected[control.name] = control.type === "number" ? control.valueAsNumber : control.value;
    reportChanged();
  });
  $("report-designer-add-label").addEventListener("click", () => addReportItem("label"));
  $("report-designer-add-field").addEventListener("click", () => addReportItem("field"));
  $("report-designer-delete").addEventListener("click", () => {
    reportDesign.items = reportDesign.items.filter((item) => item !== reportDesign.selected);
    reportDesign.selected = null;
    showReportInspector();
    reportChanged();
  });
  $("report-designer-save").addEventListener("click", saveReportDesigner);
  $("report-designer-preview").addEventListener("click", () => {
    if (reportDesign.dirty) status(reportDesignStatus, "Preview uses the saved report.");
    openReportPreview(reportDesign.entry, reportDesign.project);
  });

  // Report Preview (REPORT FORM … PREVIEW) ----------------------------------------------------
  const reportWindow = $("report-preview");
  const reportDesk = $("report-preview-desk");
  const reportText = $("report-preview-text");
  const reportPage = $("report-preview-page");
  const reportPrevious = $("report-preview-previous");
  const reportNext = $("report-preview-next");
  let report = null;

  function reportPages(data) {
    if (Array.isArray(data.pages) && data.pages.length) return data.pages.map(String);
    if (!data.html) return [];
    // Fallback: the HTML rendition is shown as plain text; report markup never executes in the IDE.
    const text = new DOMParser().parseFromString(String(data.html), "text/html").body.textContent ?? "";
    return text.trim() ? [text] : [];
  }

  function showReportPage(index) {
    if (!report) return;
    const total = report.pages.length;
    report.index = Math.max(0, Math.min(total - 1, index));
    reportText.textContent = total ? limited(report.pages[report.index]) : "";
    $("report-preview-folio").textContent = total ? `${report.index + 1}` : "";
    status(reportPage, total ? `Page ${report.index + 1} of ${total}` : "The report has no pages.");
    reportPrevious.disabled = report.index <= 0;
    reportNext.disabled = report.index >= total - 1;
    reportDesk.scrollTop = 0;
    const paper = reportText.parentElement;
    paper.classList.remove("is-turning");
    void paper.offsetWidth;
    paper.classList.add("is-turning");
  }

  async function openReportPreview(entry = selectedEntry(), id = project) {
    if (!canPreview(entry) || id === null) return;
    const owner = report = { project: id, entry, pages: [], index: 0 };
    $("report-preview-title").textContent = `Report Preview - ${baseName(entry.name)}`;
    $("report-preview-heading").textContent = "";
    reportText.textContent = "";
    $("report-preview-folio").textContent = "";
    reportPrevious.disabled = reportNext.disabled = true;
    reportWindow.classList.add("is-loading");
    mdi().open(reportWindow, false);
    status(reportPage, "Rendering…");
    try {
      const data = await post("/api/report/preview", `${id}\n${entry.id}`);
      if (report !== owner) return;
      owner.pages = reportPages(data);
      $("report-preview-heading").textContent = data.title ?? "";
      $("report-preview-heading").title = data.title ?? "";
      showReportPage(0);
      reportDesk.focus({ preventScroll: true });
    } catch (error) {
      if (report === owner) status(reportPage, error.message, true);
    } finally {
      if (report === owner) reportWindow.classList.remove("is-loading");
      updateUI();
    }
  }

  function closeReportPreview() {
    report = null;
    reportWindow.close();
    updateUI();
    return true;
  }

  reportPrevious.addEventListener("click", () => showReportPage((report?.index ?? 0) - 1));
  reportNext.addEventListener("click", () => showReportPage((report?.index ?? 0) + 1));
  $("report-preview-close").addEventListener("click", closeReportPreview);
  $("report-preview-zoom").addEventListener("change", (event) => reportDesk.style.setProperty("--rp-zoom", event.target.value));
  reportDesk.addEventListener("keydown", (event) => {
    if (!report || event.altKey || event.ctrlKey || event.metaKey) return;
    const target = { PageDown: report.index + 1, PageUp: report.index - 1, Home: 0, End: report.pages.length - 1 }[event.key];
    if (target === undefined) return;
    event.preventDefault();
    showReportPage(target);
  });
  reportWindow.addEventListener("mdi-close", (event) => {
    event.preventDefault();
    closeReportPreview();
  });

  // Code References -------------------------------------------------------------
  const referenceWindow = $("code-references");
  const referenceSearch = $("code-references-search");
  const referenceResults = $("code-references-results");
  const referenceStatus = $("code-references-status");
  let referenceRequest = null;

  function showReferences() {
    if (project === null) return;
    mdi().open(referenceWindow, false);
    referenceSearch.elements.query.focus();
  }

  function closeReferences() {
    referenceRequest = null;
    referenceResults.replaceChildren();
    referenceWindow.removeAttribute("aria-busy");
    status(referenceStatus, "");
    if (referenceWindow.open) referenceWindow.close();
  }

  async function openReference(match, id) {
    const entry = entries.find((item) => item.id === match.memberId && item.available);
    if (id !== project || !entry) {
      status(referenceStatus, "This project member is no longer available.", true);
      return;
    }
    switch (extensionOf(entry)) {
      case "prg": case "qpr": case "scx":
        if (!await openMemberEditor(entry, id, match.line) && referenceWindow.open && project === id) {
          status(referenceStatus, `Could not open ${baseName(entry.name)}.`, true);
        }
        break;
      case "vcx": await openClassDesigner(entry, id, match.location.split(".")[0]); break;
      case "mnx": await openMenuDesigner(entry, id); break;
      case "frx": await openReportDesigner(entry, id); break;
    }
  }

  function referenceRow(match, id) {
    const row = document.createElement("tr");
    const file = row.insertCell();
    const button = element("button", match.path, "reference-file");
    button.type = "button";
    file.append(button);
    row.insertCell().textContent = match.kind.toUpperCase();
    row.insertCell().textContent = match.location === "source" ? `Line ${match.line}` : `${match.location}, line ${match.line}`;
    row.insertCell().textContent = match.snippet;
    row.addEventListener("click", () => openReference(match, id));
    return row;
  }

  referenceSearch.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (project === null || !referenceWindow.open) return;
    const { query, matchCase } = referenceSearch.elements;
    if (!query.value.trim()) return status(referenceStatus, "Enter text to search for.", true);
    const owner = referenceRequest = { project };
    referenceResults.replaceChildren();
    referenceWindow.setAttribute("aria-busy", "true");
    status(referenceStatus, "Searching project…");
    try {
      const data = await post("/api/code-references/search", `${owner.project}\n${query.value}\n${matchCase.checked ? "1" : "0"}`);
      if (referenceRequest !== owner) return;
      referenceResults.replaceChildren(...data.matches.map((match) => referenceRow(match, owner.project)));
      status(referenceStatus, data.count === 1 ? "1 match" : `${data.count} matches`);
    } catch (error) {
      if (referenceRequest === owner) status(referenceStatus, error.message, true);
    } finally {
      if (referenceRequest === owner) referenceWindow.removeAttribute("aria-busy");
    }
  });

  // Class Browser ---------------------------------------------------------------
  const browserWindow = $("class-browser");
  const browserLibraries = $("class-browser-libraries");
  const browserInfo = $("class-browser-info");
  const browserProperties = $("class-browser-properties").tBodies[0];
  const browserMethods = $("class-browser-methods");
  const browserStatus = $("class-browser-status");
  const browserModify = $("class-browser-modify");
  let classBrowser = null;

  function selectBrowserClass(library, item, button) {
    classBrowser?.selected?.button.removeAttribute("aria-current");
    if (classBrowser) classBrowser.selected = item ? { library, item, button } : null;
    button?.setAttribute("aria-current", "true");
    const facts = item ? [
      ["Name", item.name], ["Base Class", item.base], ["Parent Class", item.parentClass || item.base],
      ["Parent Library", item.parentLibrary],
    ].filter(([, value]) => value) : [];
    browserInfo.replaceChildren(...facts.flatMap(([name, value]) => [element("dt", name), element("dd", value)]));
    browserProperties.replaceChildren(...(item?.properties ?? []).map(([name, value]) => {
      const row = document.createElement("tr");
      row.append(element("td", name), element("td", value, "pane-value"));
      return row;
    }));
    browserMethods.replaceChildren(...(item?.methods ?? []).map((method) => {
      const row = element("li", "", "cd-option");
      row.append(icon("method-box"), element("span", method, "cd-name"));
      return row;
    }));
    browserModify.disabled = !item;
  }

  function classLibraryTree(library) {
    const details = document.createElement("details");
    details.open = true;
    const caption = element("summary", "", "tool-disclosure");
    caption.title = library.path;
    caption.append(icon("classlib-vcx"), element("span", baseName(library.path)));
    details.append(caption);

    const names = new Map(library.classes.map((item) => [item.name.toLowerCase(), item]));
    const children = new Map();
    const parentPath = (path) => path.replaceAll("\\", "/").replace(/^\.\//, "").toLowerCase();
    const libPath = parentPath(library.path);
    for (const item of library.classes) {
      const path = parentPath(item.parentLibrary);
      const external = path && path !== libPath && path !== baseName(libPath);
      const parent = external ? `${item.parentClass} (${baseName(item.parentLibrary)})`
        : names.get(item.parentClass.toLowerCase());
      const key = parent !== item ? parent : undefined;
      if (!children.has(key)) children.set(key, []);
      children.get(key).push(item);
    }

    const rendered = new Set();
    function branch(list, item) {
      if (rendered.has(item)) return;
      rendered.add(item);
      const node = list.appendChild(document.createElement("li"));
      const button = element("button", "", "cd-option class-browser-class");
      button.type = "button";
      button.append(icon("classlib-vcx"), element("span", item.name, "cd-name"));
      button.addEventListener("click", () => selectBrowserClass(library, item, button));
      node.append(button);
      if (!classBrowser.selected) selectBrowserClass(library, item, button);
      if (children.has(item)) {
        const descendants = node.appendChild(document.createElement("ul"));
        for (const child of children.get(item)) branch(descendants, child);
      }
    }

    const root = details.appendChild(document.createElement("ul"));
    for (const item of children.get(undefined) ?? []) branch(root, item);
    for (const [key, items] of children) {
      if (typeof key !== "string") continue;
      const external = root.appendChild(element("li", key, "class-browser-parent"));
      const list = external.appendChild(document.createElement("ul"));
      for (const item of items) branch(list, item);
    }
    // A cycle has no root. Show its classes once without following the loop.
    for (const item of library.classes) branch(root, item);
    return details;
  }

  async function showClassBrowser() {
    if (project === null) return;
    mdi().open(browserWindow, false);
    if (classBrowser?.loading) return;
    const owner = classBrowser = { project, loading: true, selected: null };
    selectBrowserClass();
    browserLibraries.replaceChildren();
    browserWindow.setAttribute("aria-busy", "true");
    status(browserStatus, "Reading class libraries…");
    try {
      const { libraries } = await post("/api/class-browser/inspect", String(owner.project));
      if (classBrowser !== owner) return;
      browserLibraries.replaceChildren(...libraries.map(classLibraryTree));
      const count = libraries.reduce((total, library) => total + library.classes.length, 0);
      status(browserStatus, count === 1 ? "1 class" : `${count} classes`);
      if (mdi().active === browserWindow) owner.selected?.button.focus({ preventScroll: true });
    } catch (error) {
      if (classBrowser === owner) status(browserStatus, error.message, true);
    } finally {
      if (classBrowser === owner) {
        owner.loading = false;
        browserWindow.removeAttribute("aria-busy");
      }
    }
  }

  function closeClassBrowser() {
    classBrowser = null;
    browserWindow.removeAttribute("aria-busy");
    if (browserWindow.open) browserWindow.close();
  }

  browserModify.addEventListener("click", () => {
    const { library, item } = classBrowser.selected;
    const entry = entries.find((member) => member.id === library.memberId && member.available);
    if (entry) openClassDesigner(entry, classBrowser.project, item.row);
    else status(browserStatus, "This class library is no longer available.", true);
  });

  // Toolbox ---------------------------------------------------------------------
  const toolboxWindow = $("toolbox-window");
  const toolboxStatus = $("toolbox-status");
  const toolboxTools = new Map();
  const controlToolbar = $("form-controls");

  function toolboxItem(label, glyph, activate) {
    const button = element("button", "", "toolbox-item");
    button.type = "button";
    button.append(icon(glyph), element("span", label));
    button.addEventListener("click", activate);
    return button;
  }

  for (const name of ["Label", "TextBox", "EditBox", "CommandButton", "CheckBox", "ComboBox", "ListBox",
    "Shape", "Container", "Grid", "PageFrame", "OptionGroup", "Spinner", "Timer", "Image"]) {
    const key = name.toLowerCase();
    const tool = controlToolbar.querySelector(`[data-control-tool="${key}"]`);
    const button = toolboxItem(name, CONTROL_ICON[key] ?? "other-file", () => {
      if (!tool) return status(toolboxStatus, `${name} is unavailable in Form Designer.`, true);
      if (!window.formDesigner.open) return status(toolboxStatus, `Open a form to place a ${name}.`, true);
      if (tool.disabled) return status(toolboxStatus, "The Form Designer is busy.", true);
      if (!mdi().toolbarVisible("form-controls")) mdi().toggleToolbar("form-controls");
      tool.click();
      const placing = tool.getAttribute("aria-pressed") === "true";
      status(toolboxStatus, placing ? `Click the form to place a ${name}.` : "Placement cancelled.");
      if (placing) mdi().open("form-designer");
    });
    if (tool) {
      button.setAttribute("aria-pressed", "false");
      toolboxTools.set(tool, button);
    }
    $("toolbox-classes").append(button);
  }

  for (const [name, snippet] of [
    ["IF…ENDIF", "IF .T.\n    \nENDIF"], ["FOR…ENDFOR", "FOR lnIndex = 1 TO 10\n    \nENDFOR"],
    ["PROCEDURE…ENDPROC", "PROCEDURE MyProcedure\n    \nENDPROC"],
  ]) {
    $("toolbox-snippets").append(toolboxItem(name, "method-box", () => {
      if (window.codeEditor.insertSnippet(snippet)) status(toolboxStatus, "Snippet inserted.");
      else status(toolboxStatus, "Open an editable document in the Code Editor to insert a snippet.", true);
    }));
  }

  new MutationObserver((records) => {
    for (const { target } of records) {
      toolboxTools.get(target)?.setAttribute("aria-pressed", target.getAttribute("aria-pressed"));
    }
  }).observe(controlToolbar, { subtree: true, attributes: true, attributeFilter: ["aria-pressed"] });

  function toggleToolbox() {
    if (toolboxWindow.open && mdi().active === toolboxWindow && !toolboxWindow.classList.contains("is-minimized")) {
      toolboxWindow.close();
    } else {
      if (!toolboxWindow.open) status(toolboxStatus, "");
      mdi().open(toolboxWindow);
    }
  }

  for (const [win, close] of [[queryWindow, closeQueryDesigner], [reportDesignWindow, closeReportDesigner],
    [referenceWindow, closeReferences], [browserWindow, closeClassBrowser]]) {
    win.addEventListener("mdi-close", (event) => {
      event.preventDefault();
      close();
    });
  }
  window.addEventListener("beforeunload", (event) => {
    if (queryDirty() || reportDesign?.dirty) {
      event.preventDefault();
      event.returnValue = "";
    }
  });

  // Window and document commands -------------------------------------------------------
  function closeWindow(win) {
    switch (win?.id) {
      case "code-editor": window.codeEditor.close(); break;
      case "form-designer": window.formDesigner.close(); break;
      case "designer-properties": window.formDesigner.hideProperties(); break;
      case "command-window": hideCommand(); break;
      case "data-session": hideDataSession(); break;
      case "document-view": hideDocumentView(); break;
      case "table-designer": closeTableDesigner(); break;
      case "menu-designer": closeMenuDesigner(); break;
      case "class-designer": closeClassDesigner(); break;
      case "query-designer": closeQueryDesigner(); break;
      case "report-designer": closeReportDesigner(); break;
      case "code-references": closeReferences(); break;
      case "class-browser": closeClassBrowser(); break;
      case "debugger-window": closeDebugger(); break;
      case "report-preview": closeReportPreview(); break;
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
    if (!closeClassDesigner() || !closeTableDesigner() || !closeMenuDesigner() ||
        !closeQueryDesigner() || !closeReportDesigner()) return;
    closeReferences();
    closeClassBrowser();
    toolboxWindow.close();
    closeDebugger();
    closeReportPreview();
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
    const tool = mdi()?.active?.id;
    if (tool === "table-designer") return void saveTableDesigner();
    if (tool === "menu-designer") return void generateMenu();
    if (tool === "query-designer") return void saveQueryDesigner();
    if (tool === "report-designer") return void saveReportDesigner();
    const doc = activeDocument();
    if (doc === "code") window.codeEditor.save();
    else if (doc === "designer") window.formDesigner.save();
  }

  function revertDocument() {
    const tool = mdi()?.active?.id;
    if (tool === "query-designer") {
      if (queryDirty() && !queryState.saving && window.confirm("Discard unsaved query changes?")) {
        loadQuery(queryState.baseline);
        queryChanged();
      }
      return;
    }
    if (tool === "report-designer") {
      if (reportDesign?.dirty && !reportDesign.saving && window.confirm("Discard unsaved report changes?")) {
        loadReportDesign(reportDesign.baseline);
        status(reportDesignStatus, "");
        updateUI();
      }
      return;
    }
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
    debugger: showDebugger,
    "report-preview": () => openReportPreview(),
    "class-browser": showClassBrowser,
    "code-references": showReferences,
    toolbox: toggleToolbox,
    "debug-resume"() { debugStep("resume"); },
    "debug-over"() { debugStep("over"); },
    "debug-into"() { debugStep("into"); },
    "debug-cancel"() { debugStep("cancel"); },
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
    "data-environment"() { window.formDesigner.dataEnvironment(); },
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
        dirty: designerDirty() ?? documentDirty(doc),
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
        toolboxOpen: toolboxWindow.open,
        report: canPreview(entry),
        debuggerOpen: debuggerWindow.open,
        debugPaused: debugPaused() && !debugBusy,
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
