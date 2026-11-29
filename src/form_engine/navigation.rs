//! Form navigation syntax regressions for the shared PRG parser.

use heritage_foxpro::prg::{Error, FormMethod};

fn compile(lines: &[&str]) -> Result<FormMethod, Error> {
    FormMethod::compile(lines.join("\n"))
}

#[test]
fn compiles_navigation_and_enabled_statements() {
    let lines = [
        "   * sample comment",
        " NOTE another comment",
        "\t&& ignored command-like content",
        " LOCAL _Before, _After",
        "   _Before = RECNO() && shape: quoted text '",
        " GO Top",
        " GO bottom",
        " GO _Before",
        " SKIP 1",
        " SKIP +1",
        " SKIP -1",
        " SELECT (This.SkipTable)",
        " THIS.Parent.UpdateButtons()",
        " THIS.UpdateButtons",
        " _VFP.ActiveForm.Refresh()",
        " THIS.SetAll(\"ENABLED\", .T.)",
        " THIS.T.Enabled = .F.",
        " RETURN",
    ];
    assert!(compile(&lines).unwrap().moves_record());
}

#[test]
fn compiles_nested_conditions_and_cases() {
    let lines = [
        "IF !EMPTY(This.SkipTable)",
        "    IF EOF()",
        "        GO BOTTOM",
        "    ENDIF",
        "    DO CASE",
        "    CASE Start = Finish",
        "        IF BOF()",
        "            GO TOP",
        "        ENDIF",
        "    CASE Start = Previous",
        "        RETURN",
        "    OTHERWISE",
        "        IF TYPE(\"_VFP.ActiveForm\") = 'O'",
        "            _VFP.ActiveForm.Refresh",
        "        ENDIF",
        "    ENDCASE",
        "ENDIF",
        "IF THIS.EnableDisableOnInit",
        "    THIS.SetAll('Enabled', .F.)",
        "ENDIF",
    ];
    assert!(compile(&lines).unwrap().moves_record());
    assert!(compile(&["DO CASE", "CASE a=b", "RETURN", "ENDCASE"]).is_ok());
}

#[test]
fn compiles_else_with_release_or_navigation() {
    for condition in ["TYPE('THISFORM.Parent') = \"O\"", "EOF()"] {
        assert!(
            compile(&[
                &format!("IF {condition}"),
                "* before release",
                "THISFORMSET.Release",
                "ELSE && release the form instead",
                "THISFORM.Release()",
                "ENDIF",
            ])
            .is_ok()
        );
    }
}

#[test]
fn rejects_unsupported_and_malformed_lines() {
    for line in [
        "LOCAL a b",
        "LOCAL a,",
        "THIS.Button.Enabled = . T .",
        "RETURN; GO TOP",
        "IF EOF('different')",
        "IF TYPE('THISFORM.Parent) = 'O'",
        "CASE before == after",
        "ENDIF",
        "OTHERWISE",
    ] {
        match compile(&["* synthetic comment", line]) {
            Err(error) => assert_eq!(error.line(), 2, "{line:?}: {error}"),
            Ok(_) => panic!("accepted {line:?}"),
        }
    }
    for lines in [
        &["IF EOF()", "RETURN"][..],
        &["IF EOF()", "ENDCASE"][..],
        &["DO CASE", "ENDCASE"][..],
        &["DO CASE", "CASE a = b", "RETURN"][..],
        &[
            "DO CASE",
            "CASE a = b",
            "OTHERWISE",
            "CASE c = d",
            "ENDCASE",
        ][..],
    ] {
        assert!(compile(lines).is_err(), "{lines:?}");
    }
}

#[test]
fn bounds_input_and_block_depth() {
    assert!(compile(&[&" ".repeat(64 * 1024 + 1)]).is_err());
    let mut nested = vec!["IF EOF()"; 16];
    nested.extend(["ENDIF"; 16]);
    assert!(compile(&nested).is_ok());

    let mut nested = vec!["IF EOF()"; 65];
    nested.extend(["ENDIF"; 65]);
    assert!(compile(&nested).is_err());
}
