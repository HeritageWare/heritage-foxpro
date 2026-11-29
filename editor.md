# Visual FoxPro Code Editor

Select a source member in the Project Manager and choose **Project → Modify File**. The inspector highlights FoxPro source before opening it for editing. **File → Save** or **Ctrl+S** (Cmd+S on macOS) writes the draft to the member file. Closing a dirty editor asks whether to discard the draft. Reopen the file or run the saved member from the Project Manager. [MODIFY COMMAND](https://www.vfphelp.com/vfp9/_5wn12pdx1.htm)

| Feature | Current profile |
| --- | --- |
| Source editing | PRG, QPR, H, MPR, and TXT members support editing and saving. TXT uses plain text. The editor retains Windows-1252 or an explicit UTF-8 BOM and preserves existing line endings where the edited lines can be matched. New lines use the dominant ending. A conflicting disk change leaves the draft in the editor. |
| Syntax highlighting | Commands, functions, comments, strings and literals use a lexical presentation. Files at or above 128 Ki UTF-16 code units have a plain editing view. |
| IntelliSense completion | Type a prefix or use **Ctrl+J** or **Ctrl+Space**. Use arrow keys to select and Tab or Enter to insert. Completion draws command and function names from the local VFP Help index and declared routines and variables from the open document. A prefix such as `READ EV` can complete the whole command. `m.` narrows the list to document variables. |
| Object members | Type a dot after a receiver declared with `AS` or assigned through a literal `CREATEOBJECT()` or `NEWOBJECT()` call. The editor lists documented properties, methods and events for the supported classes. It also resolves `_SCREEN`, `_VFP`, and inheritance from `DEFINE CLASS` in the current file. |
| VCX classes | Type a class prefix after `AS` to list indexed VCX classes with unambiguous names. Use `LOCAL dialog AS CustomerDialog OF "dialogs.vcx"` or `dialog = NEWOBJECT("CustomerDialog", "dialogs.vcx")` to select an explicit library. Suggestions include saved properties, stored method names and inherited members. |
| Form objects | After `DO FORM customer.scx NAME dialog`, type `dialog.` for objects on the saved form. Follow a path such as `dialog.Details.CustomerText.` for members of a nested control. In a PRG form class, `THISFORM.` can also follow inherited controls. |
| Open-table fields | Open a DBF in the Command Window with `USE customers ALIAS Clients`. In the editor, type `Clients.` or `Clients->` to complete a field from that alias. The selected work area supplies first-field suggestions for `REPLACE`, `MODIFY MEMO` and `MODIFY GENERAL`. |
| QuickInfo and documentation | The editor shows syntax for selected catalog entries, Help links for object members, and the DBF type, width and scale for fields. **Ctrl+I** requests QuickInfo. **F1** or **VFP Help** opens the public Help topic for the current command or function, with the IntelliSense overview as a fallback. |
| Navigation | **Edit → Find**, Ctrl/Cmd+F and F3 search the active document. **Edit → Go To Line** jumps to a physical line. The procedure and function list jumps to declarations. Alt+Shift+F2 toggles a session bookmark. F2 and Shift+F2 move among bookmarks. |

[VFP IntelliSense Overview](https://www.vfphelp.com/vfp9/_5wn12p9ip.htm) · [Syntax Completion](https://www.vfphelp.com/vfp9/_5wn12p9je.htm) · [Activator, Navigation, and Terminator Keys](https://www.vfphelp.com/vfp9/_5wn12p9lp.htm) · [Keyboard Shortcuts](https://www.vfphelp.com/vfp9/_5wn12pc24.htm)

The target is Visual FoxPro 9.0 SP2. Evidence is documentation and synthetic HTTP and browser workflows. The documentation inventory includes commands beyond the runtime's executable profile. Dynamic expressions and method return types, runtime class library search order and access modifiers, multiple-form SCX name binding, argument-specific QuickInfo, Find and Replace, persistent bookmarks, IntelliSense scripts, and editing methods stored in designer memos remain pending. [Auto Table, Field, and Variable Names](https://www.vfphelp.com/vfp9/_5wn12p9ka.htm) · [Document View](https://www.vfphelp.com/vfp9/_5wn12q0nx.htm) · [Coverage](coverage/README.md)

## Project object index

Opening a source editor reads project-listed SCX/SCT and VCX/VCT pairs plus resolvable VCX dependencies within the workspace. It takes a read-only snapshot of object paths, class references, property names and method names. Files that cannot be decoded are skipped. Reopen the source editor to refresh the index. The snapshot is bounded to 32 files, 64 MiB of input, 2,048 object records and 16,384 stored member names. [DO FORM](https://www.vfphelp.com/vfp9/_5wn12pdit.htm) · [NEWOBJECT()](https://www.vfphelp.com/vfp9/_5wn12prok.htm)

## Member catalog

The checked-in catalog lists names, member kinds and Help topic IDs for 15 class and system-object indexes. To regenerate it, save the VFPX Help pages listed in [the importer](tools/coverage/import-vfp-members.py) to a local directory, using their topic IDs as `.htm` filenames. Run the importer with that directory.

```sh
python3 tools/coverage/import-vfp-members.py /path/to/help-pages coverage/vfp-members.json
```
