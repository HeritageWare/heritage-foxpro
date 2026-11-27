# Read-only Visual FoxPro DBF research profile

This specification-derived profile documents the starting point for the read-only reader. The implementation reads supported fixed-width `0x30` and `0x31` tables, including nullable fields, current autoincrement values and their descriptor metadata. It preserves backlink bytes and treats memo pointers as opaque storage. The remaining research cases guide later profiles.

## Documented layout

Offsets are zero-based. Relevant table header and field descriptor integers use little-endian byte order. The help documents `0x30` for VFP tables, `0x31` for autoincrement-enabled tables, and `0x32` for Varchar, Varbinary or Blob-enabled tables. The current reader covers fixed-width `0x30` and `0x31` descriptors. Variable-length fields and the `0x32` layout need separate evidence. [Table File Structure](https://github.com/VFPX/HelpFile/blob/b911ff18b06f421ece242c1d4dfa9fb140864a4a/sources/dv_foxhelp/html/465e7a94-51b7-4e0c-98f9-432864fe5bcc.htm)

| Bytes | Documented meaning | Initial research check |
| --- | --- | --- |
| 0 | Table type marker | Distinguish VFP from older xBase families before reading records. |
| 1–3 | Last update date components | Preserve bytes and verify the original product's handling of calendar boundaries. |
| 4–7 | Record count | Check the count against the size of the declared record area. |
| 8–9 | Offset of the first data record | Bound descriptor and backlink discovery by this offset and the input length. |
| 10–11 | Record width including the deletion flag | Validate each supported field span against the record width. |
| 28–29 | Table flags and code-page mark | Record the raw values. Recognize memo, structural CDX and database markers. Avoid host-default decoding. |
| 32 onward | 32-byte field descriptors, then `0x0D` and the backlink area | Validate that field descriptors fit before the data offset. Preserve the backlink bytes and avoid resolving a path from the header. |

A field descriptor includes its name, type, displacement, width, decimal places and flags. A physical record begins with `0x20` for an active row or `0x2A` for a row marked for deletion. Verify record width against the deletion byte as well as the field spans and measure any constraints beyond the documented layout. Keep physical deletion flags distinct from command-level visibility. VFP's `SET DELETED` is data-session scoped and its documentation describes exceptions for single-record operations and index commands. [Table File Structure](https://github.com/VFPX/HelpFile/blob/b911ff18b06f421ece242c1d4dfa9fb140864a4a/sources/dv_foxhelp/html/465e7a94-51b7-4e0c-98f9-432864fe5bcc.htm) · [SET DELETED](https://github.com/VFPX/HelpFile/blob/b911ff18b06f421ece242c1d4dfa9fb140864a4a/sources/dv_foxhelp/html/456fe115-d38a-4e98-b040-4a00308d9e5a.htm)

The code-page mark is evidence about table encoding. Compare it with `CPDBF()` and record the session code page independently. Keep undecoded bytes available for inspection and verify the behavior of unmarked and unknown marks before assigning text semantics. Start with ASCII field values for the minimum slice and add one intentionally marked non-ASCII case when the reference profile is available. [CPDBF](https://github.com/VFPX/HelpFile/blob/b911ff18b06f421ece242c1d4dfa9fb140864a4a/sources/dv_foxhelp/html/4bccff52-cbec-495f-aa32-bfadb6b1b3f6.htm) · [Supported code pages](https://github.com/VFPX/HelpFile/blob/b911ff18b06f421ece242c1d4dfa9fb140864a4a/sources/dv_foxhelp/html/a3d7b0e0-8320-44b1-8983-17c30a78c6c4.htm)

Memo blocks are a later profile. The help documents big-endian integers in the FPT headers, independently of the DBF header byte order. Evaluate structural indexes, nullable fields, variable-length field bits and database backlinks through separately evidenced cases. [Memo File Structure](https://github.com/VFPX/HelpFile/blob/b911ff18b06f421ece242c1d4dfa9fb140864a4a/sources/dv_foxhelp/html/74f53aef-fd56-4f1a-a413-4f045922db21.htm)

## First observations and fixture rights

| Case | Evidence to collect |
| --- | --- |
| One simple free table | Generate distinct synthetic values for fixed-width character, numeric, date and logical fields. Record the reference build, generated structure, header offsets, raw record bytes and field values. |
| Empty table and deleted row | Confirm header count, physical order and active/deleted markers. Exercise a scoped record listing with `SET DELETED` in both modes. Record the output channel and the command's scope. |
| Marked and unmarked code pages | Record byte-to-text behavior, `CPCURRENT()`, `CPDBF()`, and prompt state. Preserve raw bytes in any published independently authored fixture. |
| Read-only behavior | Use a disposable reference copy. Compare input SHA-256 and adjacent directory contents before and after opening it with `USE ... SHARED NOUPDATE` and closing it. Identify side effects by scope. [USE](https://github.com/VFPX/HelpFile/blob/b911ff18b06f421ece242c1d4dfa9fb140864a4a/sources/dv_foxhelp/html/10572691-e780-4704-b1aa-c6e64d1cc2e5.htm) |
| Malformed input boundaries | Independently construct small inputs with missing header bytes, invalid data offset, a missing terminator, an impossible field span, truncation, or an inflated record count. The implementation safety expectation is a bounded diagnostic without modification. Original-product diagnostics require a separately controlled observation. |

Use checked arithmetic for the declared record area and each field span. Set explicit allocation limits and avoid allocating from an unvalidated header count. Identify unsupported table profiles and flags separately from malformed files. Treat trailing-byte conventions as an observation to collect, including what the original tool writes for empty and non-empty tables.

Record fixture provenance per artifact, including generator or author, inputs, license or permission, SHA-256, and the source for each assertion. Author public bytes independently or use documented redistribution permission. Keep any original-product-generated file private until its publication rights have been verified. There are no reference fixture files or expected-output snapshots in this research draft.
