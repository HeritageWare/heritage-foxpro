import { chromium, expect } from "@playwright/test";

const browser = await chromium.launch({ timeout: 15_000 });
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  page.setDefaultTimeout(5_000);
  page.setDefaultNavigationTimeout(15_000);
  const pageErrors = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  const menubar = page.getByRole("menubar", { name: "Application menu" });
  const screen = page.getByRole("log", { name: "_SCREEN output" });
  const projectManager = page.getByRole("dialog", { name: /^Project Manager - / });
  const projectActions = page.getByRole("group", { name: "Project actions" });
  const members = page.getByRole("tree", { name: "Project members" });
  const standard = page.getByRole("toolbar", { name: "Standard", exact: true });
  const formControls = page.getByRole("toolbar", { name: "Form Controls", exact: true });
  const formTools = page.getByRole("toolbar", { name: "Form Designer", exact: true });
  const designer = page.getByRole("dialog", { name: "Form Designer - demo.scx" });
  const properties = page.getByRole("dialog", { name: "Properties - demo.scx" });
  const propertyCategories = properties.getByRole("tablist", { name: "Property categories" });
  const toolbarSave = standard.getByRole("group", { name: "File tools" }).getByRole("button", { name: "Save", exact: true });
  const canvas = designer.frameLocator('iframe[title="Form Designer canvas"]');
  const label = canvas.locator('[data-vfp-name="SummaryLabel" i]');
  const object = properties.getByLabel("Object", { exact: true });
  const left = properties.getByLabel("Left", { exact: true });
  const top = properties.getByLabel("Top", { exact: true });
  const caption = properties.getByLabel("Caption", { exact: true });
  const commandWindow = page.getByRole("dialog", { name: "Command", exact: true });
  const commandInput = commandWindow.getByRole("textbox", { name: "Visual FoxPro command" });
  const projectFilter = projectManager.getByRole("textbox", { name: "Filter project members" });
  const projectFilterCount = page.locator("#project-filter-count");
  const propertyFilter = properties.getByRole("textbox", { name: "Filter properties" });
  const dataEnvironmentTool = formTools.getByRole("button", { name: "Data Environment", exact: true });
  const settings = page.getByRole("dialog", { name: "Toolbars" });
  const runOutput = page.locator("#screen-output .screen-run").last();
  const formSession = page.getByRole("group", { name: "Form session" });
  const treeItem = (name, exact = true) => members.getByRole("treeitem", { name, exact });
  // A tree item's box includes its children; pointer actions target the item's own row.
  const row = (item) => item.locator(":scope > .tree-row .tree-label");
  const escapeRegExp = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

  async function menu(group, item) {
    await menubar.getByRole("menuitem", { name: group, exact: true }).click();
    await menubar.getByRole("menu", { name: group, exact: true })
      .getByRole("menuitem", { name: item, exact: typeof item === "string" }).click();
  }

  async function dragTo(handle, x, y) {
    const bounds = await handle.boundingBox();
    if (!bounds) throw new Error("The window does not have a visible title or grip.");
    await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    await page.mouse.down();
    await page.mouse.move(x, y, { steps: 8 });
    await page.mouse.up();
  }

  async function command(source) {
    await commandInput.fill(source);
    await commandInput.press("Enter");
  }

  async function openProject(name) {
    await menu("File", /^Open…/);
    const open = page.getByRole("dialog", { name: "Open", exact: true });
    await open.getByRole("listbox", { name: "Project" }).selectOption({ label: name });
    await open.getByRole("button", { name: "OK" }).click();
    await expect(open).toBeHidden();
    await expect(page.getByRole("dialog", { name: `Project Manager - ${name}` })).toBeVisible();
  }

  async function openForm() {
    await openProject("demo");
    await projectManager.getByRole("tab", { name: "Documents", exact: true }).click();
    const form = treeItem("demo.scx");
    const forms = treeItem("Forms");
    await expect(form).toBeVisible();
    await row(forms).dblclick();
    await expect(forms).toHaveAttribute("aria-expanded", "false");
    await expect(form).toBeHidden();
    await row(forms).dblclick();
    await form.click();
    await expect(form).toHaveAttribute("aria-selected", "true");
    await expect(projectActions.getByRole("button", { name: "Modify" })).toBeEnabled();
    await expect(projectActions.getByRole("button", { name: "Run" })).toBeEnabled();
    await expect(projectActions.getByRole("button", { name: "Add…", exact: true })).toBeEnabled();
    await expect(projectManager.getByText("demo.scx", { exact: true }).last()).toBeVisible();
    await menu("Project", "Modify File");
    await expect(designer).toBeVisible();
    await expect(properties).toBeVisible();
  }

  await page.goto(process.argv[2], { waitUntil: "domcontentloaded" });

  // The crisp SVG sprite is injected once and every toolbar glyph references it.
  await expect.poll(() => page.locator("#vfp-icon-sprite symbol").count()).toBeGreaterThanOrEqual(54);
  for (const id of ["new", "open", "save", "run", "command-window", "properties", "folder-open", "excluded", "form-scx"]) {
    await expect(page.locator(`#vfp-icon-sprite symbol#icon-${id}`)).toHaveCount(1);
  }
  await expect(standard.locator("button.tool")).toHaveCount(20);
  await expect(standard.getByRole("combobox", { name: "Database" })).toBeVisible();
  await expect(standard.getByRole("button", { name: "Run", exact: true })).toBeVisible();
  await expect(standard.getByRole("button", { name: /Run Project|Float|Dock/ })).toHaveCount(0);
  await expect(standard.getByRole("button", { name: "Class Browser" })).toBeEnabled();
  await expect(standard.getByRole("button", { name: "Code References" })).toBeEnabled();
  await expect(standard.getByRole("button", { name: "Toolbox" })).toBeEnabled();
  await expect(standard.getByRole("button", { name: "Component Gallery" })).toBeDisabled();
  await expect(page.getByText("Inspector", { exact: true })).toHaveCount(0);

  // Heritage extension: View → Theme switches the appearance live; Modern is the default.
  const theme = () => page.evaluate(() => document.documentElement.dataset.theme);
  const viewMenu = menubar.getByRole("menu", { name: "View", exact: true });
  const modernTheme = viewMenu.getByRole("menuitemradio", { name: "Modern Theme", exact: true });
  const classicTheme = viewMenu.getByRole("menuitemradio", { name: "Classic (VFP 9) Theme", exact: true });
  expect(await theme()).toBe("modern");
  await expect(page.locator("body")).toHaveCSS("font-family", /-apple-system/);
  await menubar.getByRole("menuitem", { name: "View", exact: true }).click();
  await expect(modernTheme).toHaveAttribute("aria-checked", "true");
  await expect(classicTheme).toHaveAttribute("aria-checked", "false");
  await classicTheme.click();
  await expect(viewMenu).toBeHidden();
  expect(await theme()).toBe("classic");
  await expect(page.locator("body")).toHaveCSS("font-family", /Tahoma/);
  await expect(standard.locator("button.tool")).toHaveCount(20);
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect.poll(theme).toBe("classic");
  // Keyboard: ArrowUp on the heading opens View at its last item; ArrowUp again reaches Modern.
  await menubar.getByRole("menuitem", { name: "View", exact: true }).focus();
  await page.keyboard.press("ArrowUp");
  await expect(classicTheme).toBeFocused();
  await expect(classicTheme).toHaveAttribute("aria-checked", "true");
  await page.keyboard.press("ArrowUp");
  await expect(modernTheme).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(viewMenu).toBeHidden();
  expect(await theme()).toBe("modern");
  expect(await page.evaluate(() => localStorage.getItem("heritage.vfp.theme"))).toBe("modern");
  await expect(page.locator("body")).toHaveCSS("font-family", /-apple-system/);
  await expect(standard.locator("button.tool")).toHaveCount(20);
  expect(pageErrors).toEqual([]);

  await menu("Help", "Coverage");
  const coverage = page.getByRole("dialog", { name: "Coverage" });
  const inventory = coverage.getByLabel("Inventory");
  const coverageSearch = coverage.getByLabel("Search");
  const coverageCount = coverage.getByRole("status");
  await expect(coverageCount).toHaveText(/1–60 of 3.?906 matches/);
  await coverage.getByRole("button", { name: "Next" }).click();
  await expect(coverageCount).toHaveText(/61–120 of 3.?906 matches/);
  await coverage.getByLabel("Area").selectOption("Functions");
  await coverageSearch.fill("_5wn12prd7");
  const lenTopic = coverage.getByRole("row", { name: /LEN\( \) Function/ });
  await expect(lenTopic.getByText("partial", { exact: true })).toBeVisible();
  await expect(lenTopic.getByRole("link")).toHaveAttribute("href", "https://www.vfphelp.com/vfp9/_5wn12prd7.htm");
  await coverage.getByLabel("Status").selectOption("unreviewed");
  await expect(coverageCount).toHaveText("No matches");
  await inventory.selectOption("work");
  await coverageSearch.fill("BUILD-02");
  await expect(coverage.getByRole("row", { name: /COMPILE front end/ }))
    .toContainText("Depends on PRG-02, PRG-03");
  await inventory.selectOption("cases");
  await coverageSearch.fill("new-project-creates-empty-pair");
  await expect(coverage.getByRole("row", { name: /File > New > Project/ })).toContainText("implemented");
  await inventory.selectOption("menus");
  await coverageSearch.fill("_MFI_NEW");
  await expect(coverage.getByRole("row", { name: /File → New/ })).toContainText("partial");
  await inventory.selectOption("errors");
  await coverageSearch.fill("1307");
  const division = coverage.getByRole("row", { name: /Cannot divide by 0/ });
  await expect(division).toContainText("Mapped");
  await expect(division.getByRole("link")).toHaveAttribute("href",
    "https://www.vfphelp.com/vfp9/html/81e97770-aec2-45c7-aaa9-357587f4c514.htm");
  await coverage.getByLabel("Status").selectOption({ label: "Reference only" });
  await expect(coverageCount).toHaveText("No matches");
  await coverageSearch.fill("2203");
  await expect(coverage.getByRole("row", { name: /Insufficient GDI resources/ }))
    .toContainText("Reference only");
  await coverage.getByRole("button", { name: "Close" }).click();

  // Shortcut labels follow the platform: ⌘ on macOS, Ctrl+ elsewhere.
  const mac = await page.evaluate(() => /^mac/i.test(navigator.platform));
  await menubar.getByRole("menuitem", { name: "File", exact: true }).click();
  await expect(menubar.getByRole("menu", { name: "File" }).getByRole("menuitem", { name: /^New/ }))
    .toHaveText(mac ? "New⌘N" : "NewCtrl+N");
  await expect(menubar.getByRole("menu", { name: "File" }).getByRole("menuitem", { name: /^Save As Class/ }))
    .toHaveCount(0);
  await page.keyboard.press("Escape");

  // Toolbars dock by dragging the etched grip; there are no Float/Dock buttons.
  await expect(formControls).toBeHidden();
  await expect(formTools).toBeHidden();
  const grip = standard.locator("[data-window-handle]");
  await dragTo(grip, 520, 420);
  await expect(standard).toHaveCSS("position", "fixed");
  await expect(standard.getByRole("button", { name: "Close Standard" })).toBeVisible();
  const footer = await page.getByRole("contentinfo").boundingBox();
  await dragTo(grip, 100, footer.y - 6);
  await expect(page.locator("#toolbar-dock-bottom").getByRole("toolbar", { name: "Standard", exact: true }))
    .toBeVisible();
  await expect(standard).not.toHaveCSS("position", "fixed");
  const topDock = await page.locator("#toolbar-dock-top").boundingBox();
  await dragTo(grip, 100, topDock.y + 5);
  await expect(page.locator("#toolbar-dock-top").getByRole("toolbar", { name: "Standard", exact: true }))
    .toBeVisible();
  const side = (edge) => page.locator(`#toolbar-dock-${edge}`).getByRole("toolbar", { name: "Standard", exact: true });
  const viewport = page.viewportSize();
  await dragTo(grip, viewport.width - 6, 300);
  await expect(side("right")).toBeVisible();
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(side("right")).toBeVisible();
  await grip.press("Shift+ArrowLeft");
  await expect(side("left")).toBeVisible();
  await grip.dblclick();
  await expect(standard).toHaveCSS("position", "fixed");
  await grip.dblclick();
  await expect(side("left")).toBeVisible();

  await menu("View", /^Toolbars/);
  const standardChoice = settings.getByRole("checkbox", { name: "Standard" });
  await standardChoice.uncheck();
  await expect(page.locator("#standard-tools")).toBeHidden();
  await settings.getByRole("button", { name: "Reset" }).click();
  await expect(standardChoice).toBeChecked();
  await settings.getByRole("button", { name: "Close", exact: true }).click();
  await expect(page.locator("#toolbar-dock-top").getByRole("toolbar", { name: "Standard", exact: true }))
    .toBeVisible();

  // The Command window is an MDI child; its output prints directly onto _SCREEN.
  const commandTool = standard.getByRole("button", { name: "Command Window" });
  await expect(commandTool).toHaveAttribute("aria-pressed", "false");
  await menu("Window", /^Command Window/);
  await expect(commandWindow).toBeVisible();
  await expect(commandTool).toHaveAttribute("aria-pressed", "true");
  await expect(commandInput).toBeFocused();
  await expect(commandInput).toHaveCSS("font-family", /Courier New/);
  const commandTitle = commandWindow.getByRole("heading", { name: "Command", exact: true });
  const commandPosition = await commandWindow.boundingBox();
  await commandTitle.press("ArrowLeft");
  await expect.poll(async () => (await commandWindow.boundingBox()).x).toBeLessThan(commandPosition.x);
  await commandTitle.press("Home");
  await expect.poll(async () => (await commandWindow.boundingBox()).x).toBe(commandPosition.x);
  await command("? 1 / 0");
  await expect(commandInput).toHaveValue("? 1 / 0\n");
  await expect(screen.getByText("Program Error · VFP 1307")).toBeVisible();
  await expect(screen.getByText("division by zero")).toBeVisible();
  await expect(screen.getByRole("link", { name: "VFP Help · 1307" })).toBeVisible();
  await command("ERROR '<sample>'");
  await expect(screen.getByText("Program Error · VFP 1098")).toBeVisible();
  await expect(screen.getByText("<sample>", { exact: true })).toBeVisible();
  await command("? ERROR()");
  await expect(screen.getByText("0", { exact: true })).toBeVisible();
  // Enter on an earlier line re-runs that line without retyping it.
  await commandInput.fill("? 7 * 6\n? 'unused'");
  await commandInput.evaluate((input) => input.setSelectionRange(2, 2));
  await commandInput.press("Enter");
  await expect(screen.getByText("42", { exact: true })).toBeVisible();
  await expect(commandInput).toHaveValue("? 7 * 6\n? 'unused'");
  await menu("Window", "Clear");
  await expect(screen.getByText("42", { exact: true })).toHaveCount(0);
  await commandInput.fill("? draft");
  await commandInput.press("ArrowUp");
  await expect(commandInput).toHaveValue("? 7 * 6");
  await commandInput.press("ArrowUp");
  await expect(commandInput).toHaveValue("? ERROR()");
  await commandInput.press("ArrowDown");
  await expect(commandInput).toHaveValue("? 7 * 6");
  await commandInput.press("ArrowDown");
  await expect(commandInput).toHaveValue("? draft");
  const multilineDraft = "? first\n? draft\n? last";
  await commandInput.fill(multilineDraft);
  await commandInput.evaluate((input) => input.setSelectionRange(10, 10));
  await commandInput.press("ArrowDown");
  await expect(commandInput).toHaveValue(multilineDraft);
  await commandInput.press("Alt+ArrowUp");
  await expect(commandInput).toHaveValue("? 7 * 6");
  await commandInput.press("Alt+ArrowDown");
  await expect(commandInput).toHaveValue(multilineDraft);
  await commandInput.press("Alt+ArrowUp");
  await commandInput.press("Enter");
  await expect(screen.getByText("42", { exact: true })).toBeVisible();
  await commandInput.press("Control+l");
  await expect(screen.getByText("42", { exact: true })).toHaveCount(0);
  await commandTool.click();
  await expect(commandWindow).toBeHidden();
  await menu("Window", /^Command Window/);
  await commandWindow.getByRole("button", { name: "Close Command Window" }).click();
  await expect(commandWindow).toBeHidden();

  // Project Manager: authentic tree with every category node, even when empty.
  await openProject("demo");
  for (const tab of ["All", "Data", "Documents", "Classes", "Code", "Other"]) {
    await expect(projectManager.getByRole("tab", { name: tab, exact: true })).toBeVisible();
  }
  const tabsBox = await projectManager.getByRole("tablist").boundingBox();
  const lastTab = await projectManager.getByRole("tab", { name: "Other", exact: true }).boundingBox();
  expect(lastTab.y + lastTab.height).toBeLessThanOrEqual(tabsBox.y + tabsBox.height + 1);
  for (const node of ["Data", "Databases", "Free Tables", "Queries", "Documents", "Forms", "Reports", "Labels",
    "Classes", "Class Libraries", "Code", "Programs", "API Libraries", "Applications", "Other", "Menus",
    "Text Files", "Other Files"]) {
    await expect(treeItem(node)).toHaveCount(1);
  }
  await row(treeItem("Data")).click();
  await expect(treeItem("Data")).toHaveAttribute("aria-selected", "true");
  await expect(projectActions.getByRole("button", { name: "Run" })).toBeDisabled();
  await treeItem("Data").press("ArrowLeft");
  await expect(treeItem("Data")).toHaveAttribute("aria-expanded", "false");
  await expect(treeItem("Databases")).toBeHidden();
  await treeItem("Data").press("ArrowRight");
  await expect(treeItem("Databases")).toBeVisible();
  await expect(projectManager.getByRole("searchbox")).toHaveCount(0);
  await row(treeItem("Forms")).dblclick();
  await expect(treeItem("demo.scx")).toBeHidden();
  await projectFilter.fill("DEMO");
  await expect(treeItem("demo.scx")).toBeVisible();
  await expect(treeItem("Databases")).toBeHidden();
  await expect(projectFilterCount).toHaveText(/^1 of \d+ files?$/);
  await projectFilter.fill("__no_project_match__");
  await expect(members.getByRole("treeitem")).toHaveCount(0);
  await expect(projectFilterCount).toHaveText(/^0 of \d+ files?$/);
  await projectFilter.clear();
  await expect(treeItem("Forms")).toHaveAttribute("aria-expanded", "false");
  await expect(treeItem("Databases")).toBeVisible();
  await projectManager.getByRole("button", { name: "Collapse Project Manager" }).click();
  await expect(members).toBeHidden();
  await projectManager.getByRole("button", { name: "Expand Project Manager" }).click();
  await expect(members).toBeVisible();

  // Collapsing docks the Project Manager as a compact tab strip under the toolbars; any tab expands it.
  await projectManager.getByRole("button", { name: "Collapse Project Manager" }).click();
  await expect(projectManager).toHaveClass(/is-docked-strip/);
  await expect(members).toBeHidden();
  await expect(projectManager.getByRole("heading", { name: /^Project Manager - / })).toBeHidden();
  for (const tab of ["All", "Data", "Documents", "Classes", "Code", "Other"]) {
    await expect(projectManager.getByRole("tab", { name: tab, exact: true })).toBeVisible();
  }
  const screenBox = await page.getByRole("main", { name: "_SCREEN" }).boundingBox();
  const stripBox = await projectManager.boundingBox();
  expect(Math.abs(stripBox.y - screenBox.y)).toBeLessThanOrEqual(3);
  expect(stripBox.height).toBeLessThan(60);
  expect(stripBox.width).toBeGreaterThan(screenBox.width - 8);
  await projectManager.getByRole("tab", { name: "Code", exact: true }).click();
  await expect(members).toBeVisible();
  await expect(projectManager).not.toHaveClass(/is-docked-strip/);
  await expect(projectManager.getByRole("tab", { name: "Code", exact: true })).toHaveAttribute("aria-selected", "true");
  await expect(projectManager.getByRole("button", { name: "Collapse Project Manager" })).toBeVisible();
  await projectManager.getByRole("button", { name: "Collapse Project Manager" }).click();
  await projectManager.getByRole("button", { name: "Expand Project Manager" }).click();
  await expect(projectManager).not.toHaveClass(/is-docked-strip/);
  await expect(members).toBeVisible();

  await openForm();
  await expect(designer.getByRole("button", { name: /^(Save|Discard Changes)$/ })).toHaveCount(0);
  await expect(label).toHaveText("Before");
  await expect(label).toHaveCSS("left", "32px");
  await expect(label).toHaveCSS("top", "24px");
  await expect(canvas.locator(".client")).toHaveCSS("background-size", "8px 8px");
  await expect(formTools.locator("button.tool")).toHaveCount(9);
  await expect(formTools.getByRole("button", { name: "Run Form" })).toHaveCount(0);
  await expect(formControls.getByRole("button", { name: "Text Box", exact: true })).toBeEnabled();
  await expect(propertyCategories.getByRole("tab", { name: "Methods" })).toBeEnabled();
  await expect(formTools.getByRole("button", { name: "Code Window" })).toBeEnabled();
  await expect(dataEnvironmentTool).toBeEnabled();
  await menu("View", "Data Environment");
  const dataEnvironment = page.getByRole("dialog", { name: "Data Environment - demo.scx", exact: true });
  await expect(dataEnvironment.getByText(/No bound cursors/)).toBeVisible();
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  await menubar.getByRole("menuitem", { name: "View", exact: true }).click();
  await classicTheme.click();
  await expect(dataEnvironment).toHaveCSS("font-family", /Tahoma/);
  await menubar.getByRole("menuitem", { name: "View", exact: true }).click();
  await modernTheme.click();
  await expect(dataEnvironment).toHaveCSS("font-family", /-apple-system/);
  await dataEnvironment.getByRole("button", { name: "Close Data Environment" }).click();
  await expect(dataEnvironment).toBeHidden();
  await expect(standard.getByRole("button", { name: "Properties Window" })).toHaveAttribute("aria-pressed", "true");
  await expect(toolbarSave).toBeDisabled();
  await menu("View", /^Toolbars/);
  await settings.getByRole("checkbox", { name: "Form Controls" }).uncheck();
  await expect(page.locator("#form-controls")).toBeHidden();
  await settings.getByRole("checkbox", { name: "Form Controls" }).check();
  await settings.getByRole("button", { name: "Close", exact: true }).click();
  await expect(formControls).toBeVisible();

  const designerTitle = designer.getByRole("heading", { name: "Form Designer - demo.scx" });
  const designerPosition = await designer.boundingBox();
  await designerTitle.press("ArrowRight");
  await expect.poll(async () => (await designer.boundingBox()).x).toBeGreaterThan(designerPosition.x);
  await designerTitle.press("Home");
  await expect.poll(async () => (await designer.boundingBox()).x).toBe(designerPosition.x);

  // The designer's hit area receives pointer events over the rendered canvas.
  const bounds = await label.boundingBox();
  if (!bounds) throw new Error("The form control has no rendered bounds.");
  const x = Math.round(bounds.x + bounds.width / 2);
  const y = Math.round(bounds.y + bounds.height / 2);
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + 24, y + 16);
  await page.mouse.up();
  await expect(object.locator("option:checked")).toHaveText("SummaryLabel (label)");
  await expect(left).toHaveValue("56");
  await expect(top).toHaveValue("40");
  await propertyCategories.getByRole("tab", { name: "Layout" }).click();
  await expect(caption).toBeHidden();
  await expect(left).toBeVisible();
  await propertyCategories.getByRole("tab", { name: "All" }).click();
  await propertyFilter.fill("aNcHoR");
  await expect(properties.getByLabel("Anchor", { exact: true })).toBeVisible();
  await expect(caption).toBeHidden();
  await propertyFilter.fill("LEFT");
  await expect(left).toBeVisible();
  await expect(top).toBeHidden();
  await propertyFilter.fill("__no_property_match__");
  await expect(properties.getByText("No matching properties.")).toBeVisible();
  await propertyFilter.clear();
  await expect(caption).toBeVisible();
  const propertiesPosition = await properties.boundingBox();
  await dragTo(properties.getByRole("heading", { name: "Properties - demo.scx" }), 900, 280);
  await expect.poll(async () => (await properties.boundingBox()).x).toBeLessThan(propertiesPosition.x);
  await caption.fill("After");
  await expect(label).toHaveText("After");
  await expect(properties.getByRole("textbox", { name: "Property value" })).toHaveValue("After");
  await expect(toolbarSave).toBeEnabled();
  await properties.getByRole("button", { name: "Close Properties" }).click();
  await expect(properties).toBeHidden();
  await menu("Window", "Properties");
  await expect(object).toBeFocused();
  await expect(caption).toHaveValue("After");
  await expect(formTools.getByRole("button", { name: "Properties Window" })).toBeEnabled();

  await menu("File", /^Save\s*(?:⌘|Ctrl\+)S$/);
  await expect(page.locator("#designer-status")).toHaveText("Form saved.");
  await expect(toolbarSave).toBeDisabled();
  await formTools.locator("[data-window-handle]").press("Shift+ArrowRight");
  const savedPropertiesPosition = await properties.boundingBox();
  await menu("View", /^Toolbars/);
  await settings.getByRole("checkbox", { name: "Form Controls" }).uncheck();
  await settings.getByRole("button", { name: "Close", exact: true }).click();
  await menu("File", /^Close\s*(?:⌘|Ctrl\+)W$/);
  await expect(designer).toBeHidden();
  await expect(properties).toBeHidden();
  await expect(formControls).toBeHidden();

  // Reload before reopening to discard the previous browser-side editor state.
  await page.reload({ waitUntil: "domcontentloaded" });
  await openForm();
  await expect(page.locator("#toolbar-dock-right").getByRole("toolbar", { name: "Form Designer" }))
    .toBeVisible();
  await expect(formControls).toBeHidden();
  await expect.poll(async () => (await properties.boundingBox()).x).toBe(savedPropertiesPosition.x);
  await object.selectOption({ label: "SummaryLabel (label)" });
  await expect(left).toHaveValue("56");
  await expect(top).toHaveValue("40");
  await expect(caption).toHaveValue("After");
  await expect(label).toHaveText("After");
  await expect(label).toHaveCSS("left", "56px");
  await expect(label).toHaveCSS("top", "40px");

  // Properties → Methods lists VFP 9 events and methods; stored code opens in the non-modal Code Editor.
  const methodsTab = propertyCategories.getByRole("tab", { name: "Methods" });
  const methodList = properties.getByRole("listbox", { name: "Methods and events" });
  const clickMethod = methodList.getByRole("option", { name: /^Click\b/ });
  const methodEditor = page.getByRole("dialog", { name: "demo - SummaryLabel.Click", exact: true });
  const methodCode = methodEditor.getByRole("textbox", { name: "Source code" });
  const codeStatusBar = page.locator("#code-status");
  await methodsTab.click();
  await expect(methodsTab).toHaveAttribute("aria-selected", "true");
  await expect(left).toBeHidden();
  for (const name of ["Click", "DblClick", "Destroy", "Error", "Init", "Refresh"]) {
    await expect(methodList.getByRole("option", { name: new RegExp(`^${name}\\b`) })).toHaveCount(1);
  }
  await expect(clickMethod).toContainText("[Default]");
  await expect(clickMethod.locator("use[href='#icon-event-bolt']")).toHaveCount(1);
  await expect(methodList.getByRole("option", { name: /^Refresh\b/ }).locator("use[href='#icon-method-box']")).toHaveCount(1);
  await clickMethod.dblclick();
  await expect(methodEditor).toBeVisible();
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  await expect(methodCode).toBeFocused();
  await expect(methodCode).toHaveValue("");
  await methodCode.fill("THISFORM.Summ");
  await expect(methodEditor.getByRole("option", { name: "SummaryLabel Object", exact: true })).toBeVisible();
  await methodCode.fill("THIS.Capt");
  await expect(methodEditor.getByRole("option", { name: "Caption Property", exact: true })).toBeVisible();
  await methodCode.fill("THIS.Caption = 'Clicked'");
  await expect(codeStatusBar).toHaveText("Unsaved changes.");
  await methodCode.press("Control+s");
  await expect(codeStatusBar).toHaveText("Method saved.");
  await expect(clickMethod).toContainText("[User Procedure]");
  await expect(clickMethod).toHaveClass(/is-user/);
  await expect(clickMethod.locator(".prop-name")).toHaveCSS("font-weight", /^(600|700)$/);
  await methodEditor.getByRole("button", { name: "Close", exact: true }).click();
  await expect(methodEditor).toBeHidden();
  await menu("File", /^Close\s*(?:⌘|Ctrl\+)W$/);
  await expect(designer).toBeHidden();
  await openForm();
  await object.selectOption({ label: "SummaryLabel (label)" });
  await methodsTab.click();
  await expect(clickMethod).toContainText("[User Procedure]");
  await expect(methodList.getByRole("option", { name: /^Init\b/ })).toContainText("[Default]");
  await clickMethod.click();
  await formTools.getByRole("button", { name: "Code Window" }).click();
  await expect(methodEditor).toBeVisible();
  await expect(methodCode).toHaveValue("THIS.Caption = 'Clicked'");
  await methodEditor.getByRole("button", { name: "Close", exact: true }).click();
  await expect(methodEditor).toBeHidden();
  await menu("File", /^Close\s*(?:⌘|Ctrl\+)W$/);
  await expect(designer).toBeHidden();

  // Form Controls toolbar adds controls, Layout aligns them, Set Tab Order reorders them, and Delete removes them.
  await openForm();
  await formTools.getByRole("button", { name: "Form Controls Toolbar" }).click();
  await expect(formControls).toBeVisible();
  const selectTool = formControls.getByRole("button", { name: "Select Objects" });
  const buttonTool = formControls.getByRole("button", { name: "Command Button", exact: true });
  for (const name of ["Label", "Text Box", "Edit Box", "Command Button", "Check Box", "Combo Box", "List Box", "Shape", "Container"]) {
    await expect(formControls.getByRole("button", { name, exact: true })).toBeEnabled();
  }
  await expect(selectTool).toHaveAttribute("aria-pressed", "true");
  await buttonTool.click();
  await expect(buttonTool).toHaveAttribute("aria-pressed", "true");
  await expect(selectTool).toHaveAttribute("aria-pressed", "false");
  await expect(designer.locator(".designer-hit-area")).toHaveCSS("cursor", "crosshair");
  const formClient = await canvas.locator(".client").boundingBox();
  const clientX = Math.round(formClient.x);
  const clientY = Math.round(formClient.y);
  const addedControl = page.waitForResponse((response) => response.url().endsWith("/api/designer/control/add"));
  await page.mouse.click(clientX + 160, clientY + 120);
  const addRequest = (await addedControl).request().postData().split("\n");
  expect(addRequest.slice(1, 2)).toEqual(["commandbutton"]);
  expect(Math.abs(Number(addRequest[2]) - 160)).toBeLessThanOrEqual(1);
  expect(Math.abs(Number(addRequest[3]) - 120)).toBeLessThanOrEqual(1);
  await expect(selectTool).toHaveAttribute("aria-pressed", "true");
  await expect(buttonTool).toHaveAttribute("aria-pressed", "false");
  await expect(object.locator("option:checked")).toHaveText(/ \(commandbutton\)$/);
  const newButtonLabel = (await object.locator("option:checked").textContent()).trim();
  const newButtonName = newButtonLabel.replace(/ \(commandbutton\)$/, "");
  const newButton = canvas.locator(`[data-vfp-name="${newButtonName}" i]`);
  await expect(newButton).toBeVisible();

  const layoutBar = page.getByRole("toolbar", { name: "Layout", exact: true });
  const layoutToggle = formTools.getByRole("button", { name: "Layout Toolbar" });
  await expect(layoutBar).toBeHidden();
  await layoutToggle.click();
  await expect(layoutBar).toBeVisible();
  await expect(layoutToggle).toHaveAttribute("aria-pressed", "true");
  await expect(layoutBar.locator("button.tool")).toHaveCount(8);
  await expect(layoutBar.getByRole("button", { name: "Same Width" })).toBeDisabled();
  await expect(layoutBar.getByRole("button", { name: "Center Horizontally" })).toBeEnabled();
  const widthField = properties.getByLabel("Width", { exact: true });
  const buttonWidth = Number(await widthField.inputValue()) || await newButton.evaluate((node) => node.offsetWidth);
  await layoutBar.getByRole("button", { name: "Center Horizontally" }).click();
  await expect(left).toHaveValue(String(Math.round((320 - buttonWidth) / 2)));
  await expect(page.locator("#designer-status")).toHaveText("Center Horizontally applied.");
  await expect(toolbarSave).toBeEnabled();
  // Shift+Click extends the selection; Align Top Edges moves the button to the label's top edge.
  const labelBounds = await label.boundingBox();
  await page.keyboard.down("Shift");
  await page.mouse.click(labelBounds.x + labelBounds.width / 2, labelBounds.y + labelBounds.height / 2);
  await page.keyboard.up("Shift");
  await expect(object.locator("option:checked")).toHaveText("SummaryLabel (label)");
  await expect(layoutBar.getByRole("button", { name: "Same Width" })).toBeEnabled();
  await layoutBar.getByRole("button", { name: "Align Top Edges" }).click();
  await expect(top).toHaveValue("40");
  await expect(left).toHaveValue("56");
  await object.selectOption({ label: newButtonLabel });
  await expect(top).toHaveValue("40");
  await expect(left).toHaveValue(String(Math.round((320 - buttonWidth) / 2)));
  await expect(newButton).toHaveCSS("top", "40px");
  await menu("File", /^Save\s*(?:⌘|Ctrl\+)S$/);
  await expect(page.locator("#designer-status")).toHaveText("Form saved.");
  await expect(newButton).toHaveCSS("top", "40px");

  // View → Tab Order (and the Form Designer toolbar) reorders controls by list and saves TabIndex.
  await formTools.getByRole("button", { name: "Set Tab Order" }).click();
  const tabOrder = page.getByRole("dialog", { name: "Tab Order", exact: true });
  const tabOrderOptions = tabOrder.getByRole("listbox", { name: "Tab order:" }).getByRole("option");
  await expect(tabOrderOptions).toHaveCount(2);
  const initialOrder = (await tabOrderOptions.allTextContents()).map((text) => text.replace(/^\d+\s+/, "").trim());
  expect(initialOrder.sort()).toEqual([newButtonLabel, "SummaryLabel (label)"].sort());
  const originalOrder = (await tabOrderOptions.allTextContents()).map((text) => text.replace(/^\d+\s+/, "").trim());
  await tabOrder.getByRole("listbox", { name: "Tab order:" }).selectOption({ index: 1 });
  await tabOrder.getByRole("button", { name: "Move Up" }).click();
  await expect(tabOrderOptions.first()).toHaveText(new RegExp(`^1\\s+${escapeRegExp(originalOrder[1])}$`));
  await expect(tabOrder.getByRole("button", { name: "Move Up" })).toBeDisabled();
  const orderedTabs = page.waitForResponse((response) => response.url().endsWith("/api/designer/tab-order"));
  await tabOrder.getByRole("button", { name: "OK" }).click();
  expect((await orderedTabs).ok()).toBe(true);
  await expect(tabOrder).toBeHidden();
  await expect(page.locator("#designer-status")).toHaveText("Tab order saved.");
  await menu("View", "Tab Order");
  await expect(tabOrderOptions.first()).toHaveText(new RegExp(`^1\\s+${escapeRegExp(originalOrder[1])}$`));
  await expect(tabOrderOptions.last()).toHaveText(new RegExp(`^2\\s+${escapeRegExp(originalOrder[0])}$`));
  await tabOrder.getByRole("button", { name: "Cancel" }).click();
  await expect(tabOrder).toBeHidden();

  // Document View follows the Form Designer: objects with stored methods; clicking an object selects it.
  await menu("Tools", "Document View");
  const formOutline = page.getByRole("dialog", { name: "Document View", exact: true }).getByRole("listbox", { name: "Document symbols" });
  await expect(formOutline.getByRole("option", { name: "Click [User Procedure]", exact: true })).toBeVisible();
  await formOutline.getByRole("option", { name: "SummaryLabel label", exact: true }).click();
  await expect(object.locator("option:checked")).toHaveText("SummaryLabel (label)");
  await page.getByRole("button", { name: "Close Document View" }).click();

  // Delete removes the selected control while the designer is active; Edit → Delete does the same.
  const buttonBounds = await newButton.boundingBox();
  await page.mouse.click(buttonBounds.x + buttonBounds.width / 2, buttonBounds.y + buttonBounds.height / 2);
  await expect(object.locator("option:checked")).toHaveText(newButtonLabel);
  const deletedControl = page.waitForResponse((response) => response.url().endsWith("/api/designer/control/delete"));
  await page.keyboard.press("Delete");
  expect((await deletedControl).ok()).toBe(true);
  await expect(object.locator("option", { hasText: newButtonLabel })).toHaveCount(0);
  await expect(newButton).toHaveCount(0);
  await expect(object.locator("option:checked")).toHaveText(/ \(form\)$/);
  await formControls.getByRole("button", { name: "Label", exact: true }).click();
  await page.mouse.click(clientX + 40, clientY + 180);
  await expect(selectTool).toHaveAttribute("aria-pressed", "true");
  await expect(object.locator("option:checked")).toHaveText(/ \(label\)$/);
  const extraLabel = (await object.locator("option:checked").textContent()).trim();
  expect(extraLabel).not.toBe("SummaryLabel (label)");
  await menu("Edit", "Delete");
  await expect(object.locator("option", { hasText: extraLabel })).toHaveCount(0);
  await expect(object.locator("option")).toHaveCount(2);
  await expect(toolbarSave).toBeDisabled();
  await layoutToggle.click();
  await expect(layoutBar).toBeHidden();
  await menu("File", /^Close\s*(?:⌘|Ctrl\+)W$/);
  await expect(designer).toBeHidden();
  await expect(layoutBar).toBeHidden();

  await menu("File", /^New\s*(?:⌘|Ctrl\+)N$/);
  const newFile = page.getByRole("dialog", { name: "New", exact: true });
  await expect(newFile.getByRole("radio", { name: "Project" })).toBeChecked();
  await newFile.getByRole("button", { name: "New File" }).click();
  const create = page.getByRole("dialog", { name: "Create", exact: true });
  await create.getByLabel("File name").fill("cancelled");
  await create.getByRole("button", { name: "Cancel" }).click();
  await menu("File", /^New\s*(?:⌘|Ctrl\+)N$/);
  await newFile.getByRole("button", { name: "New File" }).click();
  await create.getByLabel("File name").fill("DEMO.PJX");
  await create.getByRole("button", { name: "Save" }).click();
  await expect(create.getByRole("status")).toHaveText(/already exists/);
  await create.getByLabel("File name").fill("new-project");
  await create.getByRole("button", { name: "Save" }).click();
  await expect(create).toBeHidden();
  const newProject = page.getByRole("dialog", { name: "Project Manager - new-project" });
  await expect(newProject).toBeVisible();
  await expect(treeItem("Programs")).toBeVisible();
  await expect(treeItem("Free Tables")).toBeVisible();
  await expect(members.getByRole("treeitem", { level: 3 })).toHaveCount(0);
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(newProject).toBeVisible();
  await expect(treeItem("Class Libraries")).toBeVisible();

  // The Window menu lists open MDI windows and switches between projects via File → Open.
  await menubar.getByRole("menuitem", { name: "Window", exact: true }).click();
  await expect(menubar.getByRole("menu", { name: "Window" })
    .getByRole("menuitem", { name: "1 Project Manager - new-project" })).toBeVisible();
  await page.keyboard.press("Escape");

  async function addMember(path) {
    await menu("Project", "Add File");
    const add = page.getByRole("dialog", { name: "Add File" });
    await add.getByLabel("Relative file path").fill(path);
    await add.getByRole("button", { name: "Confirm" }).click();
    await expect(add).toBeHidden();
    await expect(treeItem(path)).toBeVisible();
  }
  async function memberAction(name) {
    await menu("Project", name);
    const action = page.getByRole("dialog", { name, exact: true });
    await action.getByRole("button", { name: "Confirm" }).click();
    await expect(action).toBeHidden();
  }

  // Project Manager New… infers the file type from the selected category node and selects the new member.
  await row(treeItem("Programs")).click();
  const newMemberButton = projectActions.getByRole("button", { name: "New…" });
  await expect(newMemberButton).toBeEnabled();
  await newMemberButton.click();
  const newMemberDialog = page.getByRole("dialog", { name: "New File", exact: true });
  await expect(newMemberDialog.getByLabel("File type")).toHaveValue("P");
  const newMemberPath = newMemberDialog.getByLabel("Relative file path");
  await expect(newMemberPath).toHaveValue(/^program\d+\.prg$/);
  await newMemberPath.fill("outline");
  const createdMember = page.waitForResponse((response) => response.url().endsWith("/api/project/new-file"));
  await newMemberDialog.getByRole("button", { name: "Create" }).click();
  expect((await createdMember).request().postData()).toMatch(/^\d+\nP\noutline\.prg$/);
  await expect(newMemberDialog).toBeHidden();
  const outlineMember = treeItem("outline.prg");
  await expect(outlineMember).toBeVisible();
  await expect(outlineMember).toHaveAttribute("aria-selected", "true");
  await expect(projectActions.getByRole("button", { name: "Modify" })).toBeEnabled();
  await expect(page.locator("#member-path")).toHaveText(/outline\.prg$/);

  // Tools → Document View lists the program's procedures, updates live, and jumps to a line on click.
  await projectActions.getByRole("button", { name: "Modify" }).click();
  const outlineEditor = page.getByRole("dialog", { name: "outline.prg", exact: true });
  const outlineCode = outlineEditor.getByRole("textbox", { name: "Source code" });
  await expect(outlineCode).toBeVisible();
  const outlineSource = "* Document View fixture\nPROCEDURE Alpha\nRETURN\nENDPROC\n\nFUNCTION Beta\nRETURN 1\nENDFUNC\n\n" +
    "DEFINE CLASS Gamma AS Custom\n  PROCEDURE Init\n  ENDPROC\nENDDEFINE";
  await outlineCode.fill(outlineSource);
  await menu("Tools", "Document View");
  const documentView = page.getByRole("dialog", { name: "Document View", exact: true });
  const documentSymbols = documentView.getByRole("listbox", { name: "Document symbols" });
  await expect(documentView).toBeVisible();
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  await expect(documentSymbols.getByRole("option")).toHaveCount(4);
  await expect(documentSymbols.getByRole("option", { name: "Alpha Line 2", exact: true })).toBeVisible();
  await expect(documentSymbols.getByRole("option", { name: "Gamma AS Custom · Line 10", exact: true })).toBeVisible();
  await expect(documentSymbols.getByRole("option", { name: "Init Line 11", exact: true })).toBeVisible();
  await documentSymbols.getByRole("option", { name: "Beta Line 6", exact: true }).click();
  await expect(page.getByText("Line 6, Column 1")).toBeVisible();
  await expect(outlineCode).toBeFocused();
  await outlineCode.fill(`${outlineSource}\n\nPROCEDURE Delta\nENDPROC`);
  await expect(documentSymbols.getByRole("option")).toHaveCount(5);
  await documentSymbols.getByRole("option", { name: "Delta Line 15", exact: true }).click();
  await expect(page.getByText("Line 15, Column 1")).toBeVisible();
  await menubar.getByRole("menuitem", { name: "Window", exact: true }).click();
  await expect(menubar.getByRole("menu", { name: "Window" })
    .getByRole("menuitem", { name: /^\d+ Document View$/ })).toBeVisible();
  await page.keyboard.press("Escape");
  await outlineCode.press("Control+s");
  await expect(page.locator("#code-status")).toHaveText("Source saved.");
  await outlineEditor.getByRole("button", { name: "Close", exact: true }).click();
  await expect(outlineEditor).toBeHidden();
  await expect(documentSymbols.getByRole("option")).toHaveCount(0);
  await expect(documentView.getByRole("status")).toHaveText(/^Open a program or form/);
  await documentView.getByRole("button", { name: "Close Document View" }).click();
  await expect(documentView).toBeHidden();
  await outlineMember.click();
  await memberAction("Remove File");
  await expect(treeItem(/outline\.prg/, false)).toHaveCount(0);

  await addMember("launch.prg");
  await addMember("notes.txt");
  await addMember("dialogs.vcx");
  await addMember("completion.scx");
  await addMember("broken.vcx");
  await projectFilter.fill("O");
  await expect(treeItem("completion.scx")).toBeVisible();
  await expect(treeItem("dialogs.vcx")).toBeVisible();
  await expect(treeItem("notes.txt")).toBeVisible();
  await expect(treeItem("launch.prg")).toBeHidden();
  await expect(projectFilterCount).toHaveText("4 of 5 files");
  await projectFilter.clear();
  await treeItem("launch.prg").click();
  await expect(projectActions.getByRole("button", { name: "Run" })).toBeEnabled();
  await expect(page.locator("#member-path")).toHaveText(/launch\.prg$/);
  await memberAction("Set Main");
  const mainProgram = treeItem(/launch\.prg Main/, false);
  await expect(mainProgram).toBeVisible();
  await expect(mainProgram.locator(".tree-label")).toHaveCSS("font-weight", "700");
  await treeItem("notes.txt").click();
  await expect(projectActions.getByRole("button", { name: "Run" })).toBeDisabled();
  await treeItem("dialogs.vcx").click();
  await expect(projectActions.getByRole("button", { name: "Run" })).toBeDisabled();
  await mainProgram.click();

  await menu("Window", /^Command Window/);
  const loadTable = page.waitForResponse((response) => response.url().endsWith("/api/command"));
  await command("USE customers ALIAS Clients");
  expect((await (await loadTable).json()).error).toBeNull();

  // Data Session: Standard toolbar toggle and Window → Data Session share the Command Window's work areas.
  const dataSessionTool = standard.getByRole("button", { name: "Data Session Window" });
  const dataSession = page.getByRole("dialog", { name: "Data Session", exact: true });
  const aliases = dataSession.getByRole("listbox", { name: "Aliases" });
  const setDeleted = dataSession.getByRole("checkbox", { name: "Set Deleted" });
  const workArea = dataSession.getByRole("group", { name: "Work area details" });
  await expect(dataSessionTool).toBeEnabled();
  await expect(dataSessionTool).toHaveAttribute("aria-pressed", "false");
  await dataSessionTool.click();
  await expect(dataSession).toBeVisible();
  await expect(dataSessionTool).toHaveAttribute("aria-pressed", "true");
  await expect(aliases.getByRole("option", { name: /^clients$/i })).toHaveCount(1);
  await expect(aliases).toHaveValue(/^clients$/i);
  await expect(workArea).toContainText(/Record: \d+\/\d+ · BOF: \.[TF]\. · EOF: \.[TF]\. · Fields: \d+/);
  await expect(setDeleted).not.toBeChecked();
  await command("SET DELETED ON");
  await expect(setDeleted).toBeChecked();
  const deletedOff = page.waitForResponse((response) => response.url().endsWith("/api/data-session/action"));
  await setDeleted.uncheck();
  expect((await (await deletedOff).json()).deleted).toBe(false);
  await expect(setDeleted).not.toBeChecked();
  await dataSessionTool.click();
  await expect(dataSession).toBeHidden();
  await expect(dataSessionTool).toHaveAttribute("aria-pressed", "false");
  await menu("Window", "Data Session");
  await expect(dataSession).toBeVisible();
  await expect(aliases).toBeFocused();
  await expect(aliases.getByRole("option", { name: /^clients$/i })).toHaveCount(1);
  await expect(dataSession.getByRole("button", { name: "Browse", exact: true })).toBeDisabled();
  await dataSession.getByRole("button", { name: "Close Data Session" }).click();
  await expect(dataSession).toBeHidden();
  await commandWindow.getByRole("button", { name: "Close Command Window" }).click();
  await menu("Project", "Modify File");
  const codeEditor = page.getByRole("dialog", { name: "launch.prg", exact: true });
  const sourceCode = codeEditor.getByRole("textbox", { name: "Source code" });
  const codeStatus = page.locator("#code-status");
  await expect(sourceCode).toBeVisible();
  await expect(codeEditor.getByRole("button", { name: /^(Save|Find Next)$/ })).toHaveCount(0);
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  const originalCode = await sourceCode.inputValue();
  await sourceCode.fill("READ EV");
  await expect(codeEditor.getByRole("option", { name: /READ EVENTS/ })).toBeVisible();
  await sourceCode.press("Tab");
  await expect(sourceCode).toHaveValue("READ EVENTS");
  await sourceCode.fill("LEN(");
  await expect(codeEditor.getByText("LEN(cExpression)", { exact: true })).toBeVisible();
  await expect(codeEditor.getByRole("link", { name: "VFP Help" })).toHaveAttribute("href", /_5wn12prd7\.htm$/);

  await sourceCode.fill("LOCAL accountNumber\n? m.acc");
  await expect(codeEditor.getByRole("option", { name: /accountNumber/ })).toBeVisible();
  await sourceCode.press("Tab");
  await expect(sourceCode).toHaveValue("LOCAL accountNumber\n? m.accountNumber");

  await sourceCode.fill("LOCAL editor AS TextBox\n? m.editor.");
  await sourceCode.press("PageDown");
  await sourceCode.press("PageDown");
  await expect(sourceCode).toHaveAttribute("aria-activedescendant", "code-choice-10");
  await sourceCode.fill("LOCAL editor AS TextBox\n? m.editor.Valu");
  await expect(codeEditor.getByRole("option", { name: "Value Property", exact: true })).toBeVisible();
  await sourceCode.press("Tab");
  await expect(sourceCode).toHaveValue("LOCAL editor AS TextBox\n? m.editor.Value");
  await expect(codeEditor.getByRole("link", { name: "VFP Help" })).toHaveAttribute("href", /_5wn12pmef\.htm$/);
  await sourceCode.fill("dialog = CREATEOBJECT('Form')\n? dialog.Capt");
  await expect(codeEditor.getByRole("option", { name: "Caption Property", exact: true })).toBeVisible();
  const classSource = "LOCAL dialog AS SampleForm\n? dialog.\nDEFINE CLASS SampleForm AS Form\n  CustomCaption = ''\nENDDEFINE";
  await sourceCode.fill(classSource);
  await sourceCode.evaluate((editor) => {
    const offset = editor.value.indexOf("\nDEFINE CLASS");
    editor.setSelectionRange(offset, offset);
  });
  await sourceCode.pressSequentially("Capt");
  await expect(codeEditor.getByRole("option", { name: "Caption Property", exact: true })).toBeVisible();
  await sourceCode.fill(classSource);
  await sourceCode.evaluate((editor) => {
    const offset = editor.value.indexOf("\nDEFINE CLASS");
    editor.setSelectionRange(offset, offset);
  });
  await sourceCode.pressSequentially("CustomCap");
  await expect(codeEditor.getByRole("option", { name: "CustomCaption Property", exact: true })).toBeVisible();
  await sourceCode.fill("LOCAL customer AS CustomerD");
  await expect(codeEditor.getByRole("option", { name: "CustomerDialog Class", exact: true })).toBeVisible();
  await sourceCode.press("Tab");
  await expect(sourceCode).toHaveValue("LOCAL customer AS CustomerDialog");

  await sourceCode.fill("LOCAL customer AS CustomerDialog OF 'dialogs.vcx'\n? customer.inherited");
  await expect(codeEditor.getByRole("option", { name: "inheritedflag Property", exact: true })).toBeVisible();
  await sourceCode.fill("customer = NEWOBJECT('CustomerDialog', 'DIALOGS.VCX')\n? customer.ResetD");
  await expect(codeEditor.getByRole("option", { name: "ResetDialog Method", exact: true })).toBeVisible();
  await sourceCode.fill("DEFINE CLASS ProjectDialog AS CustomerDialog OF 'dialogs.vcx'\nPROCEDURE Init\n? THISFORM.Details.CustomerText.Valu");
  await expect(codeEditor.getByRole("option", { name: "Value Property", exact: true })).toBeVisible();
  await sourceCode.fill("DO FORM [completion.scx] NAME customer LINKED\n? customer.SaveB");
  await expect(codeEditor.getByRole("option", { name: "SaveButton Object", exact: true })).toBeVisible();
  await sourceCode.fill("DO FORM completion NAME customer\n? m.customer.Details.CustomerText.Valu");
  await expect(codeEditor.getByRole("option", { name: "Value Property", exact: true })).toBeVisible();
  await sourceCode.press("Tab");
  await expect(sourceCode).toHaveValue("DO FORM completion NAME customer\n? m.customer.Details.CustomerText.Value");
  await expect(codeEditor.getByRole("link", { name: "VFP Help" })).toHaveAttribute("href", /_5wn12pmef\.htm$/);
  await sourceCode.fill("? clients.to");
  await expect(codeEditor.getByRole("option", { name: "TOTAL Field", exact: true })).toBeVisible();
  await expect(codeEditor.getByText("CLIENTS.TOTAL · Y(8, 4)")).toBeVisible();
  await sourceCode.press("Tab");
  await expect(sourceCode).toHaveValue("? clients.TOTAL");
  await sourceCode.fill("? Clients->Na");
  await expect(codeEditor.getByRole("option", { name: "NAME Field", exact: true })).toBeVisible();
  await sourceCode.fill("REPLACE TO");
  await expect(codeEditor.getByRole("option", { name: "TOTAL Field", exact: true })).toBeVisible();

  // Regression: scrolling a long file with horizontal overflow must keep textarea, syntax overlay,
  // and line numbers aligned and transparent in both Modern and Classic themes (no 1-line drift).
  const longLines = Array.from({ length: 245 }, (_, index) => {
    const row = index + 1;
    if (row === 228) return "THISFORM.Release && LINE_228_TARGET";
    if (row === 229) return "ENDPROC && LINE_229_INTACT";
    return `* Line ${row} ${"*".repeat(120)}`;
  });
  for (const targetTheme of [modernTheme, classicTheme]) {
    await menubar.getByRole("menuitem", { name: "View", exact: true }).click();
    await targetTheme.click();
    await sourceCode.fill(longLines.join("\n"));
    const metrics = await page.evaluate(async () => {
      const input = document.getElementById("code-input");
      const paint = document.getElementById("code-highlight");
      const lines = document.getElementById("code-lines");
      await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      input.scrollTop = input.scrollHeight;
      input.scrollLeft = 80;
      input.dispatchEvent(new Event("scroll"));
      const iStyle = getComputedStyle(input);
      const pStyle = getComputedStyle(paint);
      const lStyle = getComputedStyle(lines);
      return {
        inputColor: iStyle.color,
        lineHeightsMatch: iStyle.lineHeight === pStyle.lineHeight && iStyle.lineHeight === lStyle.lineHeight,
        paddingTopMatch: iStyle.paddingTop === pStyle.paddingTop && iStyle.paddingTop === lStyle.paddingTop,
        scrollTopSynced: input.scrollTop > 100 && paint.scrollTop === input.scrollTop && lines.scrollTop === input.scrollTop,
        scrollLeftSynced: input.scrollLeft > 0 && paint.scrollLeft === input.scrollLeft,
      };
    });
    expect(metrics).toEqual({
      inputColor: "rgba(0, 0, 0, 0)",
      lineHeightsMatch: true,
      paddingTopMatch: true,
      scrollTopSynced: true,
      scrollLeftSynced: true,
    });
    const lineInput = codeEditor.getByRole("spinbutton", { name: "Go to line" });
    await menu("Edit", /^Go To Line…/);
    await lineInput.fill("228");
    await lineInput.press("Enter");
    await expect(page.getByText("Line 228, Column 1")).toBeVisible();
    // Verify rendered line 228 in the highlight overlay aligns with line 228 in the textarea.
    const visualClick = await page.evaluate(() => {
      const input = document.getElementById("code-input");
      const paint = document.getElementById("code-highlight");
      const lineHeight = Number.parseFloat(getComputedStyle(input).lineHeight);
      const padTop = Number.parseFloat(getComputedStyle(input).paddingTop);
      const rect = input.getBoundingClientRect();
      const y = rect.top + padTop + (227 * lineHeight) - input.scrollTop + (lineHeight / 2);
      const x = rect.left + 14;
      return { x, y, scrollDrift: Math.abs(paint.scrollTop - input.scrollTop) };
    });
    expect(visualClick.scrollDrift).toBe(0);
    await page.mouse.click(visualClick.x, visualClick.y);
    await expect(page.getByText(/^Line 228, Column /)).toBeVisible();
    await sourceCode.press("Delete");
    const afterDelete = (await sourceCode.inputValue()).split("\n");
    expect(afterDelete[227]).not.toBe("THISFORM.Release && LINE_228_TARGET");
    expect(afterDelete[228]).toBe("ENDPROC && LINE_229_INTACT");
  }
  await menubar.getByRole("menuitem", { name: "View", exact: true }).click();
  await modernTheme.click();

  await sourceCode.fill(originalCode.replace("'Main'", "'Edited Main'"));
  const lineNumber = codeEditor.getByRole("spinbutton", { name: "Go to line" });
  await expect(lineNumber).toBeHidden();
  await menu("Edit", /^Go To Line…/);
  await lineNumber.fill("1");
  await lineNumber.press("Enter");
  await expect(lineNumber).toBeHidden();
  await sourceCode.press("Alt+Shift+F2");
  await expect(codeStatus).toHaveText("Bookmark added on line 1.");
  await menu("Edit", /^Go To Line…/);
  await lineNumber.fill("4");
  await lineNumber.press("Enter");
  await expect(page.getByText("Line 4, Column 1")).toBeVisible();
  await sourceCode.press("F2");
  await expect(page.getByText("Line 1, Column 1")).toBeVisible();
  await sourceCode.press("Control+f");
  const find = codeEditor.getByRole("searchbox", { name: "Look for:" });
  await expect(find).toBeFocused();
  await find.fill("Edited Main");
  await find.press("Enter");
  await expect.poll(() => sourceCode.evaluate((control) =>
    control.value.substring(control.selectionStart, control.selectionEnd))).toBe("Edited Main");
  await find.press("Escape");
  await expect(find).toBeHidden();
  await menu("File", /^Save\s*(?:⌘|Ctrl\+)S$/);
  await expect(codeStatus).toHaveText("Source saved.");
  await sourceCode.fill((await sourceCode.inputValue()) + "\n* Saved with shortcut");
  await expect(standard.getByRole("button", { name: "Save", exact: true })).toBeEnabled();
  await sourceCode.press("Control+s");
  await expect(codeStatus).toHaveText("Source saved.");
  await codeEditor.getByRole("button", { name: "Close", exact: true }).click();
  await expect(codeEditor).toBeHidden();
  await menu("Window", /^Command Window/);
  const closeTable = page.waitForResponse((response) => response.url().endsWith("/api/command"));
  await command("USE");
  expect((await (await closeTable).json()).error).toBeNull();
  await commandWindow.getByRole("button", { name: "Close Command Window" }).click();
  await menu("Project", "Modify File");
  const savedCode = await sourceCode.inputValue();
  await sourceCode.fill("? Clients->Na");
  await expect(codeEditor.getByRole("option", { name: "NAME Field", exact: true })).toHaveCount(0);
  await sourceCode.fill(savedCode);
  await codeEditor.getByRole("button", { name: "Close", exact: true }).click();
  await expect(codeEditor).toBeHidden();

  // Program output and diagnostics print onto _SCREEN.
  await menu("Window", "Clear");
  await menu("Project", "Run Project");
  await expect(screen.getByText("Program Error · VFP 1307")).toBeVisible();
  await expect(screen.getByText("launch.prg · line 8")).toBeVisible();
  await expect(screen.getByText("Cannot divide by 0.", { exact: true })).toBeVisible();
  await expect(runOutput).toHaveText("Edited Main cleaned");
  await treeItem("notes.txt").click();
  await memberAction("Exclude");
  const excluded = treeItem(/notes\.txt Excluded/, false);
  await expect(excluded).toBeVisible();
  await expect(excluded.locator("use[href='#icon-excluded']")).toHaveCount(1);
  await menu("Project", "Build…");
  const buildPlan = page.getByRole("dialog", { name: "Build Plan" });
  await expect(buildPlan.getByRole("row", { name: /launch\.prg Included · Main/ })).toBeVisible();
  await expect(buildPlan.getByRole("row", { name: /notes\.txt Excluded/ })).toBeVisible();
  await buildPlan.getByRole("button", { name: "Close" }).click();
  await excluded.click();
  await memberAction("Remove File");
  await expect(treeItem(/notes\.txt/, false)).toHaveCount(0);
  await addMember("events.prg");
  await treeItem("events.prg").click();
  await memberAction("Set Main");
  await menu("Project", "Run Project");
  await expect(formSession.getByRole("link", { name: "Open form 1" })).toBeVisible();
  await expect(formSession.getByRole("link", { name: "Open form 2" })).toBeVisible();
  await expect(runOutput).toHaveText("Before events");
  const [secondForm] = await Promise.all([
    page.waitForEvent("popup"),
    formSession.getByRole("link", { name: "Open form 2" }).click(),
  ]);
  await expect(secondForm.getByRole("heading", { name: "Events" })).toBeVisible();
  await secondForm.getByRole("button", { name: "Open another" }).click();
  await expect(secondForm.getByRole("heading", { name: "Another form opened" })).toBeVisible();
  const newForm = formSession.getByRole("link", { name: "Open form 3" });
  await expect(newForm).toBeVisible();
  const newAddress = await newForm.getAttribute("href");
  const clearEvents = formSession.getByRole("button", { name: "Clear Events" });
  await clearEvents.click();
  await expect(runOutput).toHaveText(/Before events\s+Between cycles/);
  await expect(newForm).toHaveAttribute("href", newAddress);
  await expect(secondForm.getByRole("heading", { name: "Another form opened" })).toBeVisible();
  await clearEvents.click();
  await expect(runOutput).toHaveText(/Before events\s+Between cycles\s+After events/);
  await expect(page.getByRole("link", { name: "Open form 2" })).toBeHidden();
  await secondForm.close();
  expect(pageErrors).toEqual([]);

  // VFP 9 designers open as non-modal MDI windows from the Project Manager.
  const memberModify = projectActions.getByRole("button", { name: "Modify" });
  async function newProjectFile(kind, path) {
    await projectActions.getByRole("button", { name: "New…" }).click();
    const dialog = page.getByRole("dialog", { name: "New File", exact: true });
    await dialog.getByLabel("File type").selectOption(kind);
    await dialog.getByLabel("Relative file path").fill(path);
    const created = page.waitForResponse((response) => response.url().endsWith("/api/project/new-file"));
    await dialog.getByRole("button", { name: "Create" }).click();
    expect((await created).request().postData()).toMatch(new RegExp(`^\\d+\\n${kind}\\n${escapeRegExp(path)}$`));
    await expect(dialog).toBeHidden();
    await expect(treeItem(new RegExp(`^${escapeRegExp(path)}(?: Excluded)?$`), false))
      .toHaveAttribute("aria-selected", "true");
  }
  const designerRows = (designerWindow) => designerWindow.locator("tbody tr").evaluateAll((rows) => rows.map((tableRow) =>
    Array.from(tableRow.querySelectorAll("input:not([type=checkbox]), select"), (control) => control.value.toUpperCase()).join("|")));

  // Table Designer (MODIFY STRUCTURE): Modify on a free table edits its fields; OK saves the structure.
  await newProjectFile("D", "designed.dbf");
  await expect(projectActions.getByRole("button", { name: "Browse" })).toBeEnabled();
  await expect(memberModify).toBeEnabled();
  await memberModify.click();
  const tableDesigner = page.getByRole("dialog", { name: "Table Designer - designed.dbf", exact: true });
  const tableDesignerStatus = tableDesigner.getByRole("status");
  const fieldNames = tableDesigner.getByRole("textbox", { name: /^Name, row \d+$/ });
  await expect(tableDesigner).toBeVisible();
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  await expect(tableDesigner.getByRole("tab", { name: "Fields" })).toHaveAttribute("aria-selected", "true");
  await expect(tableDesignerStatus).toHaveText(/^Fields: \d+ · Record length: \d+$/);
  const fieldCount = await fieldNames.count();
  await tableDesigner.getByRole("button", { name: "Insert" }).click();
  await expect(fieldNames).toHaveCount(fieldCount + 1);
  const insertedField = tableDesigner.locator("tbody tr.is-current");
  await expect(insertedField.getByRole("textbox", { name: /^Name, row / })).toBeFocused();
  await insertedField.getByRole("textbox", { name: /^Name, row / }).fill("AMOUNT");
  await insertedField.getByRole("combobox", { name: /^Type, row / }).selectOption("L");
  await expect(insertedField.getByRole("spinbutton", { name: /^Width, row / })).toHaveValue("1");
  await expect(insertedField.getByRole("spinbutton", { name: /^Width, row / })).toBeDisabled();
  await insertedField.getByRole("combobox", { name: /^Type, row / }).selectOption("N");
  await expect(insertedField.getByRole("spinbutton", { name: /^Decimal, row / })).toBeEnabled();
  await insertedField.getByRole("spinbutton", { name: /^Width, row / }).fill("10");
  await insertedField.getByRole("spinbutton", { name: /^Decimal, row / }).fill("2");
  await expect(tableDesignerStatus).toHaveText(/ · Unsaved changes$/);
  await menubar.getByRole("menuitem", { name: "Window", exact: true }).click();
  await expect(menubar.getByRole("menu", { name: "Window" })
    .getByRole("menuitem", { name: /^\d+ Table Designer - designed\.dbf$/ })).toBeVisible();
  await page.keyboard.press("Escape");
  const savedStructure = page.waitForResponse((response) => response.url().endsWith("/api/table-designer/save"));
  await tableDesigner.getByRole("button", { name: "OK", exact: true }).click();
  const structureLines = (await savedStructure).request().postData().split("\n");
  expect(structureLines[0]).toMatch(/designed\.dbf$/i);
  expect(structureLines).toContain("AMOUNT|N|10|2|false");
  await expect(tableDesigner).toBeHidden();
  await memberModify.click();
  await expect(tableDesigner).toBeVisible();
  await expect.poll(() => designerRows(tableDesigner)).toContain("AMOUNT|N|10|2");
  await expect(fieldNames).toHaveCount(fieldCount + 1);
  await tableDesigner.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(tableDesigner).toBeHidden();

  // Menu Designer: New… creates an MNX, Modify edits its items, and Generate… writes and previews the MPR program.
  await newProjectFile("M", "main.mnx");
  await memberModify.click();
  const menuDesigner = page.getByRole("dialog", { name: "Menu Designer - main.mnx", exact: true });
  const menuPrompts = menuDesigner.getByRole("textbox", { name: /^Prompt, row \d+$/ });
  await expect(menuDesigner).toBeVisible();
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  await expect(menuDesigner.getByRole("status")).toHaveText(/menu items|Insert a menu item/);
  const menuItemCount = await menuPrompts.count();
  await menuDesigner.getByRole("button", { name: "Insert", exact: true }).click();
  await expect(menuPrompts).toHaveCount(menuItemCount + 1);
  const menuItem = menuDesigner.locator("tbody tr.is-current");
  await expect(menuItem.getByRole("textbox", { name: /^Prompt, row / })).toBeFocused();
  await menuItem.getByRole("textbox", { name: /^Prompt, row / }).fill("\\<Customers");
  await expect(menuItem.getByRole("combobox", { name: /^Result, row / })).toHaveValue("Command");
  await menuItem.getByRole("textbox", { name: /^Command, row / }).fill("DO FORM completion");
  await menuItem.getByRole("textbox", { name: /^Shortcut, row / }).fill("CTRL+K");
  await expect(menuDesigner.getByLabel("Generated menu program")).toBeHidden();
  const generatedMenu = page.waitForResponse((response) => response.url().endsWith("/api/menu-designer/save"));
  await menuDesigner.getByRole("button", { name: "Generate…" }).click();
  const menuLines = (await generatedMenu).request().postData().split("\n");
  expect(menuLines.slice(0, 2).join("\n")).toMatch(/^\d+\n\d+$/);
  expect(menuLines).toContain("\\<Customers|Command|DO FORM completion|CTRL+K");
  await expect(menuDesigner.getByRole("status")).toHaveText(/^Generated \S+\.mpr\.$/i);
  const menuProgram = menuDesigner.getByLabel("Generated menu program");
  await expect(menuProgram).toBeVisible();
  await expect(menuProgram).toContainText("Customers");
  await expect.poll(() => designerRows(menuDesigner)).toContain("\\<CUSTOMERS|COMMAND|DO FORM COMPLETION|CTRL+K");
  await menuDesigner.getByRole("button", { name: "Close", exact: true }).click();
  await expect(menuDesigner).toBeHidden();

  // Class Designer: Modify on a VCX lists its classes; a method opens in the Code Editor and saves back to the library.
  await treeItem("dialogs.vcx").click();
  await expect(memberModify).toBeEnabled();
  await memberModify.click();
  const classDesigner = page.getByRole("dialog", { name: "Class Designer - dialogs.vcx", exact: true });
  const libraryClasses = classDesigner.getByRole("listbox", { name: "Classes" });
  const customerDialog = libraryClasses.getByRole("option", { name: /^CustomerDialog\b/i });
  await expect(classDesigner).toBeVisible();
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  await expect(customerDialog).toBeVisible();
  await customerDialog.click();
  await expect(customerDialog).toHaveAttribute("aria-selected", "true");
  const classDetails = classDesigner.getByRole("region", { name: "Class details" });
  await expect(classDetails).toContainText(/CustomerDialog/i);
  await expect(classDetails).toContainText(/BaseDialog/i);
  await expect(classDesigner.getByRole("table", { name: "Properties" }).getByRole("row", { name: /DialogState/i })).toHaveCount(1);
  const classMethodList = classDesigner.getByRole("listbox", { name: "Methods" });
  const classInit = classMethodList.getByRole("option", { name: "Init", exact: true });
  await expect(classInit).toContainText("[Default]");
  await classInit.dblclick();
  const classMethodEditor = page.getByRole("dialog", { name: /^dialogs - CustomerDialog\.Init$/i });
  const classMethodCode = classMethodEditor.getByRole("textbox", { name: "Source code" });
  await expect(classMethodEditor).toBeVisible();
  await expect(classMethodCode).toBeFocused();
  await classMethodCode.fill("THIS.DialogState = 1");
  await expect(page.locator("#code-status")).toHaveText("Unsaved changes.");
  const savedClassMethod = page.waitForResponse((response) => response.url().endsWith("/api/class-designer/method/save"));
  await classMethodCode.press("Control+s");
  expect((await savedClassMethod).request().postData()).toMatch(/^\d+\n\d+\nInit\nTHIS\.DialogState = 1$/i);
  await expect(page.locator("#code-status")).toHaveText("Method saved.");
  await expect(classInit).toContainText("[User Procedure]");
  await classMethodEditor.getByRole("button", { name: "Close", exact: true }).click();
  await expect(classMethodEditor).toBeHidden();
  await classDesigner.getByRole("button", { name: "Close Class Designer" }).click();
  await expect(classDesigner).toBeHidden();
  await memberModify.click();
  await expect(classInit).toContainText("[User Procedure]");
  await classInit.click();
  await classDesigner.getByRole("button", { name: "Code…" }).click();
  await expect(classMethodCode).toHaveValue(/THIS\.DialogState = 1/);
  await classMethodEditor.getByRole("button", { name: "Close", exact: true }).click();
  await classDesigner.getByRole("button", { name: "Close Class Designer" }).click();
  await expect(classDesigner).toBeHidden();

  // Tools → Debugger: Trace with breakpoints and the execution arrow, Locals, Watch, Call Stack and stepping.
  await treeItem("launch.prg").click();
  await menu("Tools", "Debugger");
  const debuggerWindow = page.getByRole("dialog", { name: "Debugger", exact: true });
  const debugBar = debuggerWindow.getByRole("toolbar", { name: "Debug" });
  const debugState = debuggerWindow.getByRole("status");
  const traceLines = debuggerWindow.getByRole("list", { name: "Trace" }).getByRole("listitem");
  const executionLine = debuggerWindow.locator(".dbg-line[aria-current='step']");
  const localsTable = debuggerWindow.getByRole("table", { name: "Locals" });
  const watchTable = debuggerWindow.getByRole("table", { name: "Watch" });
  const stackTable = debuggerWindow.getByRole("table", { name: "Call Stack" });
  const debugIdle = () => expect(debuggerWindow).not.toHaveAttribute("aria-busy");
  const pausedLine = async () => Number(/^Paused at line (\d+)$/.exec(await debugState.textContent())?.[1] ?? 0);
  await expect(debuggerWindow).toBeVisible();
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  await expect(debugBar.getByLabel("Program")).toHaveValue(/^\d+$/);
  await expect(debugBar.getByLabel("Program").locator("option:checked")).toHaveText("launch.prg");
  for (const name of ["Resume", "Step Over", "Step Into", "Cancel"]) {
    await expect(debugBar.getByRole("button", { name, exact: true })).toBeDisabled();
  }
  await menubar.getByRole("menuitem", { name: "Window", exact: true }).click();
  await expect(menubar.getByRole("menu", { name: "Window" }).getByRole("menuitem", { name: /^\d+ Debugger$/ })).toBeVisible();
  await page.keyboard.press("Escape");
  const debugStarted = page.waitForResponse((response) => response.url().endsWith("/api/debugger/start"));
  await debugBar.getByRole("button", { name: "Start", exact: true }).click();
  expect((await debugStarted).request().postData()).toMatch(/^\d+\n\d+\n$/);
  await debugIdle();
  await expect(debugState).toHaveText(/^Paused at line \d+$/);
  expect(await traceLines.count()).toBeGreaterThanOrEqual(8);
  await expect(executionLine).toHaveCount(1);
  await expect(executionLine).toHaveAttribute("data-line", String(await pausedLine()));
  await expect(stackTable.locator("tbody")).toContainText(/launch/i);
  const startLine = await pausedLine();
  await debugBar.getByRole("button", { name: "Step Over", exact: true }).click();
  await debugIdle();
  await expect.poll(pausedLine).not.toBe(startLine);
  await expect.poll(pausedLine).toBeGreaterThan(0);

  // Watch expressions evaluate in the paused program and can be removed.
  await debuggerWindow.getByLabel("Watch expression").fill("6 * 7");
  await debuggerWindow.getByRole("button", { name: "Add", exact: true }).click();
  await debugIdle();
  await expect(watchTable.getByRole("row", { name: /^6 \* 7\s+42\b/ })).toHaveCount(1);
  await expect(debuggerWindow.getByLabel("Watch expression")).toHaveValue("");
  await watchTable.getByRole("button", { name: "Remove watch 6 * 7" }).click();
  await debugIdle();
  await expect(watchTable.getByRole("row", { name: /^6 \* 7/ })).toHaveCount(0);

  // Step Into (button, then F8) until the CATCH variable appears in Locals.
  const caughtLocal = localsTable.getByRole("row", { name: /^handled\b/i });
  await debugBar.getByRole("button", { name: "Step Into", exact: true }).click();
  await debugIdle();
  for (let step = 0; step < 8 && !(await caughtLocal.count()) && await pausedLine(); step++) {
    await page.keyboard.press("F8");
    await debugIdle();
  }
  await expect(caughtLocal).toHaveCount(1);
  await expect(debugState).toHaveText(/^Paused at line \d+$/);
  await debugBar.getByRole("button", { name: "Cancel", exact: true }).click();
  await debugIdle();
  await expect(debugState).toHaveText(/^(Cancelled|Finished)$/);
  await expect(executionLine).toHaveCount(0);
  await expect(debugBar.getByRole("button", { name: "Step Over", exact: true })).toBeDisabled();

  // A breakpoint set in the Trace margin is sent with the next Start; Start stops directly on it, and Resume (F5) runs to the end.
  const breakpointGutter = debuggerWindow.getByRole("button", { name: "Breakpoint at line 4", exact: true });
  await breakpointGutter.click();
  await expect(breakpointGutter).toHaveAttribute("aria-pressed", "true");
  const debugRestarted = page.waitForResponse((response) => response.url().endsWith("/api/debugger/start"));
  await debugBar.getByRole("button", { name: "Start", exact: true }).click();
  expect((await debugRestarted).request().postData()).toMatch(/^\d+\n\d+\n4$/);
  await debugIdle();
  await expect(debugState).toHaveText("Paused at line 4");
  await expect(breakpointGutter).toHaveAttribute("aria-pressed", "true");
  await debugBar.getByRole("button", { name: "Resume", exact: true }).press("F5");
  await debugIdle();
  await expect(debugState).not.toHaveText(/^Paused/);
  await expect(debugBar.getByRole("button", { name: "Resume", exact: true })).toBeDisabled();
  await debuggerWindow.getByRole("button", { name: "Close Debugger" }).click();
  await expect(debuggerWindow).toBeHidden();

  // Query Designer: structured criteria and SQL Preview edit the same QPR.
  await newProjectFile("Q", "totals.qpr");
  await memberModify.click();
  const queryDesigner = page.getByRole("dialog", { name: "Query Designer - totals.qpr", exact: true });
  const querySql = queryDesigner.getByLabel("SQL Preview");
  const queryTables = queryDesigner.getByLabel("Tables", { exact: true });
  const queryFields = queryDesigner.getByLabel("Fields", { exact: true });
  await expect(queryTables).toHaveValue("sample_table");
  await queryTables.fill("designed");
  await queryFields.fill("AMOUNT");
  const distinct = queryDesigner.getByRole("checkbox", { name: "Distinct" });
  await distinct.check();
  await expect(querySql).toHaveValue(/SELECT DISTINCT AMOUNT ;\nFROM designed/);
  await distinct.uncheck();
  await querySql.fill("SELECT AMOUNT FROM designed WHERE AMOUNT >= 0 ORDER BY AMOUNT DESC INTO CURSOR designer_results");
  await expect(queryDesigner.getByLabel("Filter (WHERE)")).toHaveValue("AMOUNT >= 0");
  await expect(queryDesigner.getByLabel("Order By")).toHaveValue("AMOUNT DESC");
  await expect(queryDesigner.getByLabel("Into Cursor/Table")).toHaveValue("CURSOR designer_results");
  await queryDesigner.getByLabel("Filter (WHERE)").fill("AMOUNT >= 1");
  const savedQuery = page.waitForResponse((response) => response.url().endsWith("/api/query-designer/save"));
  await queryDesigner.getByRole("button", { name: "Save", exact: true }).click();
  const queryReply = await savedQuery;
  expect(queryReply.ok()).toBe(true);
  expect(queryReply.request().postData()).toMatch(/^\d+\n\d+\nSELECT AMOUNT ;\nFROM designed ;\nWHERE AMOUNT >= 1 ;\nORDER BY AMOUNT DESC ;\nINTO CURSOR designer_results$/);
  await expect(queryDesigner.getByRole("status")).toHaveText("Query saved.");
  const ranQuery = page.waitForResponse((response) => response.url().endsWith("/api/run"));
  await queryDesigner.getByRole("button", { name: "Run", exact: true }).click();
  expect((await ranQuery).ok()).toBe(true);
  await queryDesigner.getByRole("button", { name: "Close Query Designer" }).click();
  await expect(queryDesigner).toBeHidden();
  await menu("Project", "Modify File");
  await expect(queryDesigner.getByLabel("Filter (WHERE)")).toHaveValue("AMOUNT >= 1");
  await queryDesigner.getByRole("button", { name: "Close Query Designer" }).click();

  // Code References opens a QPR match as source and jumps to the matching line.
  const references = page.getByRole("dialog", { name: "Code References", exact: true });
  const referencesToolbar = standard.getByRole("button", { name: "Code References", exact: true });
  await referencesToolbar.click();
  await expect(references).toBeVisible();
  await references.getByRole("button", { name: "Close Code References" }).click();
  await menu("Tools", "Code References");
  await references.getByLabel("Look for").fill("designer_results");
  await references.getByLabel("Match case").check();
  const searched = page.waitForResponse((response) => response.url().endsWith("/api/code-references/search"));
  await references.getByRole("button", { name: "Search", exact: true }).click();
  expect((await searched).request().postData()).toMatch(/^\d+\ndesigner_results\n1$/);
  const queryMatch = references.getByRole("row", { name: /totals\.qpr QPR Line 5 .*designer_results/i });
  await expect(queryMatch).toBeVisible();
  await queryMatch.getByRole("button", { name: /totals\.qpr$/ }).click();
  const queryEditor = page.getByRole("dialog", { name: "totals.qpr", exact: true });
  const queryCode = queryEditor.getByRole("textbox", { name: "Source code" });
  await expect(queryCode).toBeFocused();
  expect(await queryCode.evaluate((input) => input.value.slice(0, input.selectionStart).split("\n").length)).toBe(5);

  // Toolbox categories can be collapsed, and snippets insert at the editor caret.
  const toolbox = page.getByRole("dialog", { name: "Toolbox", exact: true });
  const toolboxToolbar = standard.getByRole("button", { name: "Toolbox", exact: true });
  await toolboxToolbar.click();
  await expect(toolbox).toBeVisible();
  await expect(toolboxToolbar).toHaveAttribute("aria-pressed", "true");
  const baseClasses = toolbox.getByText("Base Classes", { exact: true });
  const toolboxLabel = toolbox.getByRole("button", { name: "Label", exact: true });
  await toolboxLabel.click();
  await expect(toolbox.getByRole("status")).toHaveText("Open a form to place a Label.");
  await baseClasses.click();
  await expect(toolboxLabel).toBeHidden();
  await toolbox.getByText("Code Snippets", { exact: true }).click();
  await toolbox.getByRole("button", { name: "IF…ENDIF", exact: true }).click();
  await expect(queryCode).toHaveValue(/IF \.T\.\n    \nENDIF/);
  page.once("dialog", (dialog) => dialog.accept());
  await queryEditor.getByRole("button", { name: "Close", exact: true }).click();
  await expect(queryEditor).toBeHidden();
  await references.getByRole("button", { name: "Close Code References" }).click();
  await toolbox.getByRole("button", { name: "Close Toolbox" }).click();

  // Inspect library inheritance and open the selected class in Class Designer.
  const classBrowser = page.getByRole("dialog", { name: "Class Browser", exact: true });
  await menu("Tools", "Class Browser");
  await expect(classBrowser.getByText("dialogs.vcx", { exact: true })).toBeVisible();
  await classBrowser.getByRole("button", { name: "Close Class Browser" }).click();
  const inspected = page.waitForResponse((response) => response.url().endsWith("/api/class-browser/inspect"));
  await standard.getByRole("button", { name: "Class Browser", exact: true }).click();
  expect((await inspected).request().postData()).toMatch(/^\d+$/);
  const inheritedClass = classBrowser.locator("li.class-browser-parent", { hasText: "BaseDialog" })
    .getByRole("button", { name: "CustomerDialog", exact: true });
  await inheritedClass.click();
  await expect(inheritedClass).toHaveAttribute("aria-current", "true");
  const browserDetails = classBrowser.getByRole("region", { name: "Class details" });
  await expect(browserDetails).toContainText(/Parent Class\s*BaseDialog/i);
  await expect(browserDetails.getByRole("table", { name: "Properties" })).toContainText("DialogState");
  await expect(browserDetails.getByRole("list", { name: "Methods" })).toContainText("Init");
  await classBrowser.getByRole("button", { name: "Modify Class" }).click();
  await expect(customerDialog).toHaveAttribute("aria-selected", "true");
  await classDesigner.getByRole("button", { name: "Close Class Designer" }).click();
  await classBrowser.getByRole("button", { name: "Close Class Browser" }).click();

  // Selecting a Toolbox base class arms and cancels the matching Form Controls tool.
  await treeItem("completion.scx").click();
  // Supply binding metadata to the UI while the designer endpoint exposes layout properties only.
  const designerOpenRoute = "**/api/designer/open";
  await page.route(designerOpenRoute, async (route) => {
    const response = await route.fetch();
    const snapshot = await response.json();
    snapshot.cursors = [{ alias: "Clients", source: "customers.dbf", fields: ["ID", "Name"] }];
    snapshot.objects.push({ row: 999, name: "ActiveCheck", class: "checkbox", properties: { controlsource: '"CLIENTS.Active"' } });
    await route.fulfill({ response, json: snapshot });
  });
  await memberModify.click();
  const completionForm = page.getByRole("dialog", { name: "Form Designer - completion.scx", exact: true });
  await expect(completionForm).toBeVisible();
  await page.unroute(designerOpenRoute);
  await dataEnvironmentTool.click();
  const boundEnvironment = page.getByRole("dialog", { name: "Data Environment - completion.scx", exact: true });
  await expect(boundEnvironment.getByText("customers.dbf")).toBeVisible();
  await expect(boundEnvironment.getByRole("list", { name: "Fields in Clients", exact: true }).getByRole("listitem"))
    .toHaveText(["ID", "Name", "Active"]);
  const completionProperties = page.getByRole("dialog", { name: "Properties - completion.scx", exact: true });
  await completionProperties.getByLabel("Object", { exact: true }).selectOption({ label: "ActiveCheck (checkbox)" });
  const completionPropertyFilter = completionProperties.getByRole("textbox", { name: "Filter properties" });
  await completionPropertyFilter.fill("CONTROLsource");
  await expect(completionProperties.getByLabel("ControlSource", { exact: true })).toHaveValue("CLIENTS.Active");
  await expect(completionProperties.getByLabel("Caption", { exact: true })).toBeHidden();
  await completionPropertyFilter.clear();
  await menu("Tools", "Toolbox");
  await expect(toolbox).toBeVisible();
  await baseClasses.click();
  const controlLabel = formControls.getByRole("button", { name: "Label", exact: true });
  await toolboxLabel.click();
  await expect(controlLabel).toHaveAttribute("aria-pressed", "true");
  await expect(toolboxLabel).toHaveAttribute("aria-pressed", "true");
  await toolboxLabel.click();
  await expect(controlLabel).toHaveAttribute("aria-pressed", "false");
  await toolbox.getByRole("button", { name: "Close Toolbox" }).click();
  await completionForm.getByRole("button", { name: "Close Form Designer" }).click();
  await expect(boundEnvironment).toBeHidden();

  // Report Designer writes the band layout, and Preview uses the saved FRX.
  await newProjectFile("R", "summary.frx");
  const previewMember = projectActions.getByRole("button", { name: "Preview" });
  await expect(previewMember).toBeEnabled();
  await menu("Project", "Modify File");
  const reportDesigner = page.getByRole("dialog", { name: "Report Designer - summary.frx", exact: true });
  for (const name of ["Title", "Page Header", "Detail", "Page Footer", "Summary"]) {
    await expect(reportDesigner.getByRole("heading", { name, exact: true })).toBeVisible();
  }
  await reportDesigner.getByRole("button", { name: "Add Field" }).click();
  await expect(reportDesigner.getByRole("combobox", { name: "Band", exact: true })).toHaveValue("detail");
  await reportDesigner.getByLabel("Expression").fill("98765");
  await reportDesigner.getByLabel("X", { exact: true }).fill("100");
  await reportDesigner.getByLabel("Y", { exact: true }).fill("32");
  await reportDesigner.getByLabel("Width", { exact: true }).fill("1250");
  await reportDesigner.getByLabel("Height", { exact: true }).fill("160");
  const reportField = reportDesigner.getByRole("button", { name: "field 98765", exact: true });
  await reportField.click();
  await expect(reportField).toHaveAttribute("aria-pressed", "true");
  await expect(reportDesigner.getByRole("combobox", { name: "Kind", exact: true })).toHaveValue("field");
  const savedReport = page.waitForResponse((response) => response.url().endsWith("/api/report-designer/save"));
  await reportDesigner.getByRole("button", { name: "Save", exact: true }).click();
  const reportReply = await savedReport;
  expect(reportReply.request().postData().split("\n")).toContain("detail\tfield\t98765\t100\t32\t1250\t160");
  expect(reportReply.ok()).toBe(true);
  await expect(reportDesigner.getByRole("status")).toHaveText("Report saved.");
  await reportDesigner.getByRole("button", { name: "Preview", exact: true }).click();
  const reportPreview = page.getByRole("dialog", { name: "Report Preview - summary.frx", exact: true });
  const reportPageStatus = reportPreview.getByRole("status");
  await expect(reportPreview).toBeVisible();
  await expect(page.locator("dialog[open]:modal")).toHaveCount(0);
  await expect(reportPageStatus).toHaveText(/^Page 1 of \d+$/);
  await expect(reportPreview.getByRole("region", { name: "Report page" })).toBeVisible();
  await expect(reportPreview.getByRole("button", { name: "Previous Page" })).toBeDisabled();
  const reportPages = Number(/of (\d+)$/.exec(await reportPageStatus.textContent())[1]);
  if (reportPages > 1) {
    await reportPreview.getByRole("button", { name: "Next Page" }).click();
    await expect(reportPageStatus).toHaveText(`Page 2 of ${reportPages}`);
    await reportPreview.getByRole("button", { name: "Previous Page" }).click();
    await expect(reportPageStatus).toHaveText(`Page 1 of ${reportPages}`);
  } else {
    await expect(reportPreview.getByRole("button", { name: "Next Page" })).toBeDisabled();
  }
  await reportPreview.getByRole("button", { name: "Close", exact: true }).click();
  await expect(reportPreview).toBeHidden();
  await reportDesigner.getByRole("button", { name: "Close Report Designer" }).click();
  await expect(reportDesigner).toBeHidden();
  await previewMember.click();
  await expect(reportPageStatus).toHaveText(/^Page 1 of \d+$/);
  await reportPreview.getByRole("button", { name: "Close", exact: true }).click();

  // The designer fixtures leave the project's member list as the CLI test expects.
  for (const name of ["designed.dbf", "main.mnx", "totals.qpr", "summary.frx"]) {
    const item = treeItem(new RegExp(`^${escapeRegExp(name)}(?: Excluded)?$`), false);
    await item.click();
    await memberAction("Remove File");
    await expect(item).toHaveCount(0);
  }
  expect(pageErrors).toEqual([]);
} finally {
  await browser.close();
}
