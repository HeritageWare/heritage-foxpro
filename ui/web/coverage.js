(() => {
  "use strict";

  const dialog = document.getElementById("coverage");
  const inventory = document.getElementById("coverage-inventory");
  const search = document.getElementById("coverage-search");
  const area = document.getElementById("coverage-area");
  const status = document.getElementById("coverage-filter");
  const summary = document.getElementById("coverage-summary");
  const results = document.getElementById("coverage-results");
  const count = document.getElementById("coverage-count");
  const previous = document.getElementById("coverage-previous");
  const next = document.getElementById("coverage-next");
  const pageSize = 60;
  const scopes = {
    topics: "Topics from the VFP 9 SP2 Help table of contents. Unreviewed topics await assessment. Topic counts measure the documentation inventory.",
    work: "Implementation packets with dependencies and acceptance criteria. Each packet covers a selected part of the roadmap.",
    cases: "Individually testable behavior and its evidence. A passing synthetic case covers the stated profile.",
    errors: "Numeric error references from the VFP 9 SP2 Help. Mapped entries describe specific conditions in the current PRG runtime.",
    menus: "Historical menu entries and explicitly labeled Heritage extensions. Status describes the available menu action.",
  };
  let page = 0;
  let load;
  let openDocumentation;
  const catalogs = {};

  function text(tag, value, className) {
    const element = document.createElement(tag);
    element.textContent = value;
    if (className) element.className = className;
    return element;
  }

  function link(title, url) {
    const anchor = text("a", title, "coverage-source");
    anchor.href = url;
    anchor.target = "_blank";
    anchor.rel = "noopener";
    anchor.addEventListener("click", (event) => {
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      event.preventDefault();
      openDocumentation(url);
    });
    return anchor;
  }

  async function read(url) {
    const response = await fetch(url);
    if (!response.ok) throw new Error("Coverage inventory unavailable.");
    return response.json();
  }

  async function loadHelp() {
    const [help, implementation, cases] = await Promise.all([
      read("/vfp-help.json"), read("/implementation-coverage.json"), read("/coverage-cases.json"),
    ]);
    const topics = new Map();
    const reviews = new Map(implementation.reviews.flatMap((review) =>
      review.topics.map((id) => [id, review])));
    const related = new Map();
    for (const entry of implementation.work) {
      for (const id of entry.topics) {
        if (!related.has(id)) related.set(id, []);
        related.get(id).push(entry.id);
      }
    }
    const casesByTopic = new Map();
    for (const entry of cases.cases) {
      for (const id of entry.topics) {
        if (!casesByTopic.has(id)) casesByTopic.set(id, []);
        casesByTopic.get(id).push(entry.id);
      }
    }
    for (const topic of help.topics) {
      const parent = topics.get(topic.parent);
      const path = parent ? [...parent.path, parent.title] : [];
      const review = reviews.get(topic.id);
      topics.set(topic.id, {
        id: topic.id, title: topic.title, area: topic.kind, path,
        context: path.join(" › "),
        status: review?.status ?? "unreviewed",
        detail: review ? `${review.note} Evidence: ${review.evidence}.` : "",
        related: related.get(topic.id) ?? [],
        cases: casesByTopic.get(topic.id) ?? [],
        url: help.baseUrl + topic.id + ".htm",
      });
    }
    catalogs.topics = { rows: [...topics.values()], source: help.source };
    catalogs.work = {
      rows: implementation.work.map((entry) => ({
        ...entry, detail: [entry.baseline && `Current scope: ${entry.baseline}`,
          `Acceptance: ${entry.acceptance}`].filter(Boolean).join(" "),
        context: entry.depends.length ? `Depends on ${entry.depends.join(", ")}` : "",
        references: entry.topics.map((id) => topics.get(id)),
      })),
      source: help.source,
    };
    catalogs.cases = {
      rows: cases.cases.map((entry) => ({
        ...entry, area: entry.packet,
        detail: [`Expected: ${entry.expected}`, entry.evidence && `Evidence: ${entry.evidence}`]
          .filter(Boolean).join(" "),
        references: entry.topics.map((id) => topics.get(id)),
      })),
      source: help.source,
    };
  }

  async function loadErrors() {
    const catalog = await read("/vfp-errors.json");
    catalogs.errors = {
      source: catalog.source,
      labels: { partial: "Mapped", unreviewed: "Reference only" },
      rows: catalog.errors.map(({ code, title, url, condition }) => ({
        id: String(code), title, url, area: "PRG errors",
        status: condition ? "partial" : "unreviewed",
        detail: condition ? `${condition}. Evidence: documentation and synthetic tests.` :
          "Available by number in the ERROR command.",
      })),
    };
  }

  function loadMenus(catalog) {
    catalogs.menus = {
      rows: catalog.menus.flatMap((menu) => menu.items.filter(Boolean).map((item) => ({
        title: `${menu.label} → ${item.label}`, id: item.id,
        area: menu.label, status: item.status, detail: item.note,
        context: item.extension ? "Heritage extension" : "",
        references: (menu.sources ?? []).map((source) => ({
          title: source === "system" ? "System Menu Names" :
            source.replace(/^[a-z]|[A-Z]/g, (letter, position) => position ? ` ${letter}` : letter.toUpperCase()),
          url: catalog.sources[source],
        })).filter((source) => source.url),
      }))),
      source: catalog.sources.system,
      limitations: catalog.menus.filter((menu) => menu.unmapped)
        .map((menu) => `${menu.label}: ${menu.unmapped}`),
    };
  }

  function refreshAreas() {
    const dataset = catalogs[inventory.value];
    const rows = dataset?.rows ?? [];
    for (const option of status.options) {
      option.hidden = Boolean(option.value && dataset?.labels && !dataset.labels[option.value]);
      option.textContent = dataset?.labels?.[option.value] ?? option.dataset.label;
    }
    const selected = area.value;
    const areas = [...new Set(rows.map((row) => row.area))].sort();
    area.replaceChildren(new Option("All", ""), ...areas.map((name) => new Option(name)));
    if (areas.includes(selected)) area.value = selected;
  }

  function render() {
    const dataset = catalogs[inventory.value];
    if (!dataset) {
      summary.textContent = "Loading the inventory…";
      results.replaceChildren();
      count.textContent = "";
      previous.disabled = next.disabled = true;
      return;
    }
    const { rows, source, limitations, labels } = dataset;
    const statuses = labels ?? { implemented: "Implemented", partial: "Partial",
      pending: "Pending", unreviewed: "Unreviewed" };
    const totals = Object.fromEntries(Object.keys(statuses).map((key) => [key, 0]));
    for (const row of rows) totals[row.status]++;
    summary.replaceChildren(
      document.createTextNode(`${scopes[inventory.value]} ${rows.length.toLocaleString()} total · ` +
        Object.entries(totals).map(([label, value]) => `${value.toLocaleString()} ${statuses[label].toLowerCase()}`).join(" · ") + " "),
      link("Source", source),
    );
    if (limitations?.length) {
      const details = document.createElement("details");
      details.append(text("summary", "Known menu inventory gaps"));
      const list = document.createElement("ul");
      list.append(...limitations.map((gap) => text("li", gap)));
      details.append(list);
      summary.append(details);
    }

    const terms = search.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const matches = rows.filter((row) => {
      if (area.value && area.value !== row.area) return false;
      if (status.value && status.value !== row.status) return false;
      if (!terms.length) return true;
      const keywords = [row.id, row.title, row.area, row.context, row.detail, ...(row.related ?? []),
        ...(row.cases ?? [])]
        .join(" ").toLowerCase();
      return terms.every((term) => keywords.includes(term));
    });
    const first = page * pageSize;
    const shown = matches.slice(first, first + pageSize);
    count.textContent = shown.length
      ? `${(first + 1).toLocaleString()}–${(first + shown.length).toLocaleString()} of ${matches.length.toLocaleString()} matches`
      : "No matches";
    previous.disabled = page === 0;
    next.disabled = (page + 1) * pageSize >= matches.length;
    results.replaceChildren();
    results.scrollTop = 0;
    if (!shown.length) return;

    const table = document.createElement("table");
    const heading = table.createTHead().insertRow();
    for (const title of ["Item", "Status", "Scope and references"]) {
      const column = text("th", title);
      column.scope = "col";
      heading.append(column);
    }
    const body = table.createTBody();
    for (const item of shown) {
      const row = body.insertRow();
      const name = row.insertCell();
      name.append(item.url ? link(item.title, item.url) : text("strong", item.title));
      name.append(text("div", [item.id, item.area].filter(Boolean).join(" · "), "coverage-detail"));
      row.append(text("td", labels?.[item.status] ?? item.status, `coverage-status ${item.status}`));
      const detail = row.insertCell();
      if (item.context) detail.append(text("div", item.context, "coverage-detail"));
      if (item.detail) detail.append(text("div", item.detail, "coverage-detail"));
      if (item.related?.length) detail.append(text("div", `Roadmap: ${item.related.join(", ")}`, "coverage-detail"));
      if (item.cases?.length) detail.append(text("div", `Cases: ${item.cases.join(", ")}`, "coverage-detail"));
      for (const reference of item.references ?? []) detail.append(link(reference.title, reference.url));
    }
    results.append(table);
  }

  function filter() {
    page = 0;
    render();
  }

  for (const option of status.options) option.dataset.label = option.textContent;

  inventory.addEventListener("change", () => {
    area.value = "";
    status.value = "";
    refreshAreas();
    filter();
  });
  search.addEventListener("input", filter);
  area.addEventListener("change", filter);
  status.addEventListener("change", filter);
  previous.addEventListener("click", () => { page--; render(); });
  next.addEventListener("click", () => { page++; render(); });

  window.coverageCatalog = {
    open(menuCatalog, onOpenDocumentation) {
      openDocumentation = onOpenDocumentation;
      if (!catalogs.menus) loadMenus(menuCatalog);
      dialog.showModal();
      search.focus();
      render();
      load ??= Promise.all([loadHelp(), loadErrors()]).catch(() => { load = undefined; });
      load.then(() => {
        if (!dialog.open) return;
        if (!catalogs[inventory.value]) {
          summary.textContent = "Could not load the coverage inventory. Close and reopen to retry.";
          return;
        }
        refreshAreas();
        render();
      });
    },
  };
})();
