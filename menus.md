# Visual FoxPro 9.0 SP2 menu coverage

Choose **Help → Coverage → Menus** in Heritage FoxPro to see the menu actions, search by name or system ID, and filter by status. The app renders its menus and this inventory from the same [catalog](ui/web/menu-catalog.json). The other Coverage views describe the [Help topics and implementation roadmap](coverage/README.md).

| Status | Meaning |
| --- | --- |
| Implemented | The action is available in its current workspace or host context. |
| Partial | The action works for the file types, runtime features, or input contexts described in the catalog. |
| Pending | The action has an inventory entry and no current implementation. |

The catalog includes every action ID listed in the public System Menu Names reference, excluding menu containers and separators. It also includes commands verified in the Project Manager, Form Designer, Browse, Format, Data Environment, Database Designer, Report Designer, and Debugger references. Contextual inventories are still incomplete. For example, the complete Report Designer menu, application-defined menus, and the supported FoxPro language and function surface have separate coverage. **Project → Run Project**, **Window → Project Manager**, **Help → Coverage** and the **View** theme entries are marked as Heritage FoxPro extensions.

**View → Modern Theme** (default) and **View → Classic (VFP 9) Theme** switch the appearance immediately, without reloading, and keep open windows and unsaved edits. The active theme shows a check mark, and the choice is saved in browser storage under `heritage.vfp.theme`. Both themes use the same menus, toolbars, MDI windows and keyboard behavior. Classic reproduces the Win32 bevels, Tahoma, Courier New and pixel-snapped icons, while Modern uses system fonts, hairline borders and soft elevation.

The enabled portions include opening projects, saving SCX/SCT edits, text editing, executing supported project members, opening the Command Window, and inspecting DBF rows. **Program → Do** chooses from members of the active project. **Project → Browse File** displays up to 50 physical records at a time, preserving deleted-record markers, fixed-width text padding, and the CLI's escaped byte representation. Data entry, filter and order expressions, and index or memo interpretation remain pending.

The macOS desktop and browser use the same menu model and visual footer. The macOS host provides file selection, application exit, clipboard commands, and the native system editing shortcuts. Browser file opening is scoped to projects listed by the running workspace. The menu inventory records command-level implementation and is independent of full SP2 conformance.

References: [System Menu Names](https://www.vfphelp.com/vfp9/_5wn12pc5k.htm), [Project Manager Window](https://www.vfphelp.com/vfp9/_5wn12q0q4.htm), [Form Designer](https://www.vfphelp.com/vfp9/_5wn12py3r.htm), [Browse Window](https://www.vfphelp.com/vfp9/_5wn12q0e7.htm), [Debugger Keyboard Shortcuts and Menus](https://www.vfphelp.com/vfp9/_5wn12q0nm.htm). Per-context sources are listed in the catalog.
