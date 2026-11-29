import { chromium, expect } from "@playwright/test";

const browser = await chromium.launch({ timeout: 15_000 });
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  page.setDefaultTimeout(5_000);
  page.setDefaultNavigationTimeout(15_000);
  const menubar = page.getByRole("menubar", { name: "Application menu" });
  const projectActions = page.getByRole("group", { name: "Project actions" });
  const members = page.getByRole("navigation", { name: "Project members" });
  const standard = page.getByRole("group", { name: "Standard", exact: true });
  const formControls = page.getByRole("group", { name: "Form Controls", exact: true });
  const formTools = page.getByRole("group", { name: "Form Designer toolbar", exact: true });
  const designer = page.getByRole("dialog", { name: "Form Designer — demo.scx" });
  const properties = designer.getByRole("complementary", { name: "Properties" });
  const propertyCategories = designer.getByRole("group", { name: "Property categories" });
  const toolbarSave = page.getByRole("group", { name: "File tools" }).getByRole("button", { name: "Save", exact: true });
  const canvas = designer.frameLocator('iframe[title="Form Designer canvas"]');
  const label = canvas.locator('[data-vfp-name="SummaryLabel" i]');
  const object = designer.getByLabel("Object", { exact: true });
  const left = designer.getByLabel("Left", { exact: true });
  const top = designer.getByLabel("Top", { exact: true });
  const caption = designer.getByLabel("Caption", { exact: true });

  async function menu(group, item) {
    await menubar.getByRole("menuitem", { name: group, exact: true }).click();
    await menubar.getByRole("menu", { name: group, exact: true })
      .getByRole("menuitem", { name: item, exact: true }).click();
  }

  async function dragTo(handle, x, y) {
    const bounds = await handle.boundingBox();
    if (!bounds) throw new Error("The window does not have a visible title or grip.");
    await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    await page.mouse.down();
    await page.mouse.move(x, y, { steps: 8 });
    await page.mouse.up();
  }

  async function openForm() {
    await page.getByRole("combobox", { name: "Project", exact: true }).selectOption({ label: "demo" });
    await page.getByRole("button", { name: "Documents", exact: true }).click();
    const form = members.getByRole("button", { name: "demo.scx", exact: true });
    await expect(form).toBeVisible();
    await members.getByText("Forms", { exact: true }).click();
    await expect(form).toBeHidden();
    await members.getByText("Forms", { exact: true }).click();
    await form.click();
    await expect(projectActions.getByRole("button", { name: "Modify" })).toBeEnabled();
    await expect(projectActions.getByRole("button", { name: "Add", exact: true })).toBeEnabled();
    await menu("Project", "Modify File");
    await expect(designer).toBeVisible();
  }

  await page.goto(process.argv[2], { waitUntil: "domcontentloaded" });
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

  await expect(formControls).toBeHidden();
  await standard.getByRole("button", { name: "Float Standard" }).click();
  await expect(standard).toHaveCSS("position", "fixed");
  const footer = await page.getByRole("contentinfo").boundingBox();
  await dragTo(standard.locator("[data-window-handle]"), 100, footer.y - 8);
  await expect(page.locator("#toolbar-dock-bottom").getByRole("group", { name: "Standard", exact: true }))
    .toBeVisible();
  await expect(standard.getByRole("button", { name: "Float Standard" })).toBeVisible();
  const topDock = await page.locator(".app-header").boundingBox();
  await dragTo(standard.locator("[data-window-handle]"), 100, topDock.y + 5);
  await expect(page.locator("#toolbar-dock-top").getByRole("group", { name: "Standard", exact: true }))
    .toBeVisible();
  const side = (edge) => page.locator(`#toolbar-dock-${edge}`).getByRole("group", { name: "Standard", exact: true });
  const viewport = page.viewportSize();
  await dragTo(standard.locator("[data-window-handle]"), viewport.width - 9, 150);
  await expect(side("right")).toBeVisible();
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(side("right")).toBeVisible();
  await standard.locator("[data-window-handle]").press("Shift+ArrowLeft");
  await expect(side("left")).toBeVisible();

  await menu("View", "Toolbars");
  const settings = page.getByRole("dialog", { name: "Toolbars" });
  const standardChoice = settings.getByRole("checkbox", { name: "Standard" });
  await standardChoice.uncheck();
  await expect(page.locator("#standard-tools")).toBeHidden();
  await settings.getByRole("button", { name: "Reset" }).click();
  await expect(standardChoice).toBeChecked();
  await settings.getByRole("button", { name: "Close" }).click();
  await expect(page.locator("#toolbar-dock-top").getByRole("group", { name: "Standard", exact: true }))
    .toBeVisible();

  await menu("Window", /^Command Window/);
  const commandWindow = page.getByRole("region", { name: "Command Window" });
  const commandTitle = commandWindow.getByRole("heading", { name: "Command Window" });
  const commandPosition = await commandWindow.boundingBox();
  await commandTitle.press("ArrowLeft");
  await expect.poll(async () => (await commandWindow.boundingBox()).x).toBeLessThan(commandPosition.x);
  await commandTitle.press("Home");
  await expect.poll(async () => (await commandWindow.boundingBox()).x).toBe(commandPosition.x);
  const commandInput = commandWindow.getByRole("textbox", { name: "Visual FoxPro command" });
  await commandInput.fill("? 1 / 0");
  await commandInput.press("Enter");
  const commandLog = commandWindow.getByRole("log");
  await expect(commandLog.getByText("Program Error · VFP 1307")).toBeVisible();
  await expect(commandLog.getByText("division by zero")).toBeVisible();
  await expect(commandLog.getByRole("link", { name: "VFP Help · 1307" })).toBeVisible();
  await commandInput.fill("ERROR '<sample>'");
  await commandInput.press("Enter");
  await expect(commandLog.getByText("Program Error · VFP 1098")).toBeVisible();
  await expect(commandLog.getByText("<sample>", { exact: true })).toBeVisible();
  await commandInput.fill("? ERROR()");
  await commandInput.press("Enter");
  await expect(commandLog.getByText("0", { exact: true })).toBeVisible();
  await commandWindow.getByRole("button", { name: "Close Command Window" }).click();

  await openForm();
  await expect(label).toHaveText("Before");
  await expect(label).toHaveCSS("left", "32px");
  await expect(label).toHaveCSS("top", "24px");
  await expect(canvas.locator(".client")).toHaveCSS("background-size", "8px 8px");
  await expect(formControls.getByRole("button", { name: "Text Box", exact: true })).toBeDisabled();
  await expect(propertyCategories.getByRole("button", { name: "Methods" })).toBeDisabled();
  await expect(toolbarSave).toBeDisabled();
  await expect(designer.getByRole("button", { name: "Save", exact: true })).toBeDisabled();
  await menu("View", "Toolbars");
  await settings.getByRole("checkbox", { name: "Form Controls" }).uncheck();
  await expect(page.locator("#form-controls")).toBeHidden();
  await settings.getByRole("checkbox", { name: "Form Controls" }).check();
  await settings.getByRole("button", { name: "Close" }).click();
  await expect(formControls).toBeVisible();

  const designerTitle = designer.getByRole("heading", { name: "Form Designer — demo.scx" });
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
  await propertyCategories.getByRole("button", { name: "Layout" }).click();
  await expect(caption).toBeHidden();
  await expect(left).toBeVisible();
  await propertyCategories.getByRole("button", { name: "All" }).click();
  await properties.getByRole("button", { name: "Float Properties" }).click();
  await expect(properties).toHaveCSS("position", "fixed");
  const propertiesPosition = await properties.boundingBox();
  await dragTo(properties.getByRole("heading", { name: "Properties" }), 490, 280);
  await expect.poll(async () => (await properties.boundingBox()).x).toBeLessThan(propertiesPosition.x);
  await expect(properties.getByRole("button", { name: "Dock Properties" })).toBeVisible();
  await caption.fill("After");
  await expect(label).toHaveText("After");
  await expect(toolbarSave).toBeEnabled();
  await properties.getByRole("button", { name: "Close Properties" }).click();
  await expect(properties).toBeHidden();
  await menu("Window", "Properties");
  await expect(object).toBeFocused();
  await expect(caption).toHaveValue("After");
  await properties.getByRole("button", { name: "Dock Properties" }).click();
  await expect(properties.getByRole("button", { name: "Float Properties" })).toBeVisible();
  await expect(formTools.getByRole("button", { name: "Properties" })).toBeEnabled();

  await menu("File", /^Save\s*(?:⌘|Ctrl\+)S$/);
  await expect(designer.getByRole("status")).toHaveText("Form saved.");
  await expect(toolbarSave).toBeDisabled();
  await formTools.locator("[data-window-handle]").press("Shift+ArrowRight");
  await properties.getByRole("button", { name: "Float Properties" }).click();
  const savedPropertiesPosition = await properties.boundingBox();
  await menu("View", "Toolbars");
  await settings.getByRole("checkbox", { name: "Form Controls" }).uncheck();
  await settings.getByRole("button", { name: "Close" }).click();
  await menu("File", /^Close\s*(?:⌘|Ctrl\+)W$/);
  await expect(designer).toBeHidden();
  await expect(formControls).toBeHidden();

  // Reload before reopening to discard the previous browser-side editor state.
  await page.reload({ waitUntil: "domcontentloaded" });
  await openForm();
  await expect(page.locator("#toolbar-dock-right").getByRole("group", { name: "Form Designer toolbar" }))
    .toBeVisible();
  await expect(formControls).toBeHidden();
  await expect(properties.getByRole("button", { name: "Dock Properties" })).toBeVisible();
  await expect.poll(async () => (await properties.boundingBox()).x).toBe(savedPropertiesPosition.x);
  await object.selectOption({ label: "SummaryLabel (label)" });
  await expect(left).toHaveValue("56");
  await expect(top).toHaveValue("40");
  await expect(caption).toHaveValue("After");
  await expect(label).toHaveText("After");
  await expect(label).toHaveCSS("left", "56px");
  await expect(label).toHaveCSS("top", "40px");
  await menu("File", /^Close\s*(?:⌘|Ctrl\+)W$/);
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
  await expect(page.getByRole("combobox", { name: "Project", exact: true })
    .locator("option:checked")).toHaveText("new-project");
  await expect(page.getByText("This project has no members.")).toBeVisible();
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(page.getByText("This project has no members.")).toBeVisible();

  async function addMember(path) {
    await menu("Project", "Add File");
    const add = page.getByRole("dialog", { name: "Add File" });
    await add.getByLabel("Relative file path").fill(path);
    await add.getByRole("button", { name: "Confirm" }).click();
    await expect(add).toBeHidden();
    await expect(members.getByRole("button", { name: path, exact: true })).toBeVisible();
  }
  async function memberAction(name) {
    await menu("Project", name);
    const action = page.getByRole("dialog", { name, exact: true });
    await action.getByRole("button", { name: "Confirm" }).click();
    await expect(action).toBeHidden();
  }

  await addMember("launch.prg");
  await addMember("notes.txt");
  await members.getByRole("button", { name: "launch.prg", exact: true }).click();
  await memberAction("Set Main");
  await expect(members.getByRole("button", { name: /launch\.prg Main/ })).toBeVisible();
  await menu("Project", "Run Project");
  const output = page.getByRole("region", { name: "Output", exact: true });
  await expect(output.getByText("Program Error · VFP 1307")).toBeVisible();
  await expect(output.getByText("launch.prg · line 8")).toBeVisible();
  await expect(output.getByText("Cannot divide by 0.", { exact: true })).toBeVisible();
  await expect(output.locator("#output-text")).toHaveText("Main cleaned");
  await members.getByRole("button", { name: "notes.txt", exact: true }).click();
  await memberAction("Exclude");
  await expect(members.getByRole("button", { name: /notes\.txt Excluded/ })).toBeVisible();
  await menu("Project", "Build…");
  const buildPlan = page.getByRole("dialog", { name: "Build Plan" });
  await expect(buildPlan.getByRole("row", { name: /launch\.prg Included · Main/ })).toBeVisible();
  await expect(buildPlan.getByRole("row", { name: /notes\.txt Excluded/ })).toBeVisible();
  await buildPlan.getByRole("button", { name: "Close" }).click();
  await members.getByRole("button", { name: /notes\.txt Excluded/ }).click();
  await memberAction("Remove File");
  await expect(members.getByRole("button", { name: /notes\.txt/ })).toBeHidden();
  await addMember("events.prg");
  await members.getByRole("button", { name: "events.prg", exact: true }).click();
  await memberAction("Set Main");
  await menu("Project", "Run Project");
  await expect(output.getByRole("link", { name: "Open form 1" })).toBeVisible();
  await expect(output.getByRole("link", { name: "Open form 2" })).toBeVisible();
  await expect(output.locator("#output-text")).toHaveText("Before events");
  const [secondForm] = await Promise.all([
    page.waitForEvent("popup"),
    output.getByRole("link", { name: "Open form 2" }).click(),
  ]);
  await expect(secondForm.getByRole("heading", { name: "Events" })).toBeVisible();
  await secondForm.getByRole("button", { name: "Open another" }).click();
  await expect(secondForm.getByRole("heading", { name: "Another form opened" })).toBeVisible();
  const newForm = output.getByRole("link", { name: "Open form 3" });
  await expect(newForm).toBeVisible();
  const newAddress = await newForm.getAttribute("href");
  const clearEvents = output.getByRole("button", { name: "Clear Events" });
  await clearEvents.click();
  await expect(output.locator("#output-text")).toHaveText(/Before events\s+Between cycles/);
  await expect(newForm).toHaveAttribute("href", newAddress);
  await expect(secondForm.getByRole("heading", { name: "Another form opened" })).toBeVisible();
  await clearEvents.click();
  await expect(output.locator("#output-text")).toHaveText(/Before events\s+Between cycles\s+After events/);
  await expect(output.getByRole("link", { name: "Open form 2" })).toBeHidden();
  await secondForm.close();
} finally {
  await browser.close();
}
