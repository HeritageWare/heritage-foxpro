# BUILD-04 original compiled artifact research

Target release is Visual FoxPro 9.0 SP2. Evidence in this note comes from the public Help. Exact reference builds, filenames, bytes and hashes belong in private verification records.

| Artifact | Documented behavior | Initial format validation |
| --- | --- | --- |
| FXP | `COMPILE` translates PRG source to an object file. Debug and encryption options can change the output. `DO` can run a compiled program. | Establish versioned header and bytecode fixtures by varying one compile option at a time. Verify source name handling, then validate code and table ranges before interpreting any instruction. |
| APP | `BUILD APP` combines project components into an application that runs from FoxPro. Included resources travel with the application. Excluded files can remain external. | Verify a format discriminator, entry point and resource directory independently. Bounds-check offsets, lengths and overlaps before interpreting names or data. |
| EXE/DLL | `BUILD EXE` and `BUILD DLL` have distinct host, runtime and Automation requirements. | Treat Windows executable-format validation, FoxPro runtime requirements and native launch as independent work. |
| DCT/SCT/VCT/LBT/FRT | Designer and database compilation can store compiled code in memo fields instead of an FXP file. | Parse each asset's table and memo directory first. Verify any executable region against a separately documented compiler profile. |

[COMPILE](https://www.vfphelp.com/vfp9/_5wn12pcx6.htm) · [BUILD APP](https://www.vfphelp.com/vfp9/_5wn12pctr.htm) · [DO](https://www.vfphelp.com/vfp9/_5wn12pdii.htm) · [BUILD EXE](https://www.vfphelp.com/vfp9/_5wn12pcuc.htm)

The Help describes commands and observable behavior. The current evidence does not establish signatures, container offsets, instruction encodings or version identifiers. Filenames and preliminary prefix observations provide leads for differential analysis. A loader requires independent format fixtures, rejection tests for malformed input, and verified observable execution before it is enabled. The next evidence batch should compile synthetic inputs with early return, branches, literal tables, and embedded resources, and hold each original artifact privately with its compilation settings and output trace.

[Coverage cases](cases.json) · [Implementation roadmap](README.md)
