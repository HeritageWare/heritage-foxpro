# BUILD-04 original compiled artifact research

Target release is Visual FoxPro 9.0 SP2. Evidence in this note comes from the public Help. Exact reference builds, filenames, bytes and hashes belong in private verification records.

| Artifact | Documented behavior | Initial format validation |
| --- | --- | --- |
| FXP | `COMPILE` translates PRG source to an object file. Debug and encryption options can change the output. `DO` can run a compiled program. | The candidate validator checks the `FE F2` signature, reads version and flags, and bounds-checks a little-endian procedure directory and its code spans. |
| APP | `BUILD APP` combines project components into an application that runs from FoxPro. Included resources travel with the application. Excluded files can remain external. | Verify a format discriminator, entry point and resource directory independently. Bounds-check offsets, lengths and overlaps before interpreting names or data. |
| EXE/DLL | `BUILD EXE` and `BUILD DLL` have distinct host, runtime and Automation requirements. | Treat Windows executable-format validation, FoxPro runtime requirements and native launch as independent work. |
| DCT/SCT/VCT/LBT/FRT | Designer and database compilation can store compiled code in memo fields instead of an FXP file. | Parse each asset's table and memo directory first. Verify any executable region against a separately documented compiler profile. |

[COMPILE](https://www.vfphelp.com/vfp9/_5wn12pcx6.htm) · [BUILD APP](https://www.vfphelp.com/vfp9/_5wn12pctr.htm) · [DO](https://www.vfphelp.com/vfp9/_5wn12pdii.htm) · [BUILD EXE](https://www.vfphelp.com/vfp9/_5wn12pcuc.htm)

The FXP validator is **implemented-unverified**. Synthetic byte arrays exercise invalid signatures, incomplete headers, directory ranges, and overflowing or overlapping code spans. The candidate uses a 16-byte header with directory offset, entry count and code offset, followed by entries containing a code offset and length. Original FXP offsets, version identifiers and optional debug or encryption regions require reference artifacts. Original compiled artifact execution remains a separate coverage item.

[Coverage cases](cases.json) · [Implementation roadmap](README.md)
