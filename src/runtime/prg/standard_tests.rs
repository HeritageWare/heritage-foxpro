//! Live PRG tests with independently authored inputs.

use super::{CommandSession, run};

fn output(source: &str) -> String {
    let mut bytes = Vec::new();
    run(source, &mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn live_standard_functions_accept_scalar_and_date_values() {
    let source = r#"
        ? PADL(ALLTRIM(" x "), 3, "0"), STRTRAN("a-b-a", "a", "c")
        ? GETWORDNUM("red,green,blue", 2, ","), GETWORDCOUNT("red green")
        ? BITOR(BITLSHIFT(1, 3), BITXOR(3, 1)), ROUND(SQRT(2), 3), MOD(-3, 2)
        SET CENTURY ON
        SET DATE TO BRITISH
        SET MARK TO "-"
        SET HOURS TO 24
        SET SECONDS OFF
        dayValue = CTOD("29-02-2024")
        stamp = DATETIME(YEAR(dayValue), MONTH(dayValue), DAY(dayValue), 14, 5, 6)
        ? DTOC(dayValue), DTOS(TTOD(stamp)), HOUR(stamp), TTOC(stamp)
        ? VARTYPE(stamp), VARTYPE(m.missing), ICASE(.F., m.missing, .T., "yes")
        ? CAST("12.3" AS N(5, 1)), CAST(1 AS C(3)), RGB(1, 2, 3)
        ? SET("CENTURY"), SET("MARK"), SET("HOURS"), EVL("", "fallback")
        SET MEMOWIDTH TO 8
        ? MEMLINES("abcdefghij"), MLINE("abcdefghij", 2)
    "#;
    assert_eq!(
        output(source),
        "\r\n00x c-b-c\r\ngreen 2\r\n10 1.414 1\r\n29-02-2024 20240229 14 29-02-2024 14:05\r\nT U yes\r\n12.3 1   197121\r\nON - 24 fallback\r\n2 ij"
    );
}

#[test]
fn arrays_use_live_scopes_and_array_functions() {
    let source = r#"
        LOCAL ARRAY matrix[2,2]
        PUBLIC ARRAY shared(1)
        PRIVATE ARRAY hidden(1)
        shared[1] = 6
        hidden(1) = 7
        DO update
        m.matrix[1,1] = 3
        STORE 30 TO matrix(1,2)
        matrix(2,1) = 1
        STORE 10 TO matrix[2,2]
        =ASORT(matrix)
        ? ALEN(matrix), ALEN(matrix,1), ALEN(matrix,2), AELEMENT(matrix,2,2)
        ? ASUBSCRIPT(matrix,3,1), ASCAN(matrix,30), matrix[1,2]
        ? ACOPY(matrix, copied), ADEL(copied,1), AINS(copied,1), copied(2,1)
        ? ALINES(lines, "first" + CHR(10) + "second"), lines(2)
        result = 0
        FOR EACH item IN matrix
            IF item = 10
                LOOP
            ENDIF
            result = result + item
        ENDFOR
        ? result, shared(1), hidden(1)
        RETURN
        PROCEDURE update
            LOCAL ARRAY hidden(1)
            hidden(1) = 99
            shared(1) = 8
        ENDPROC
    "#;
    assert_eq!(
        output(source),
        "\r\n4 2 2 4\r\n2 4 10\r\n4 1 1 3\r\n2 second\r\n34 8 7"
    );
}

#[test]
fn command_sessions_keep_array_and_environment_state() {
    let mut session = CommandSession::default();
    let mut bytes = Vec::new();
    session
        .execute(
            "DECLARE values[2]\nvalues(2) = 5\nSET DECIMALS TO 4\nSET NULL ON",
            &mut bytes,
        )
        .unwrap();
    session
        .execute(
            "? values[2], ALEN(values), SET('DECIMALS'), SET('NULL')",
            &mut bytes,
        )
        .unwrap();
    assert_eq!(bytes, b"\r\n5 2 4 ON");
}

#[test]
fn text_with_assert_wait_and_object_members_share_scope() {
    let source = r#"
        obj = CREATEOBJECT("Sample")
        WITH obj
            .Caption = "Hello"
            .Bump()
            WITH .Child
                .Caption = "world"
            ENDWITH
            ? .Caption, .Child.Caption
        ENDWITH
        TEXT TO draft NOSHOW TEXTMERGE
        * <<obj.Caption>> <<obj.Child.Caption>>
        #literal
        ENDTEXT
        TEXT TO draft ADDITIVE NOSHOW TEXTMERGE PRETEXT 1
            Number <<obj.Count>>
        ENDTEXT
        ? draft
        ? AMEMBERS(members, obj, 1) > 0
        SET ASSERTS ON
        ASSERT obj.Count = 1 MESSAGE "unexpected count"
        TRY
            ASSERT .F. MESSAGE "failed check"
        CATCH
            ? AERROR(errors), errors(1,1), errors(1,2)
        ENDTRY
        WAIT "done" TO answer NOWAIT
        ? EMPTY(answer)
        RETURN
        DEFINE CLASS Sample AS Custom
            Caption = ""
            Count = 0
            ADD OBJECT Child AS Custom
            PROCEDURE Bump
                THIS.Count = THIS.Count + 1
            ENDPROC
        ENDDEFINE
    "#;
    let text = output(source);
    assert!(text.contains("Hello world"), "{text:?}");
    assert!(
        text.contains("* Hello world\r\n        #literal"),
        "{text:?}"
    );
    assert!(text.contains("Number 1"), "{text:?}");
    assert!(
        text.contains("\r\n.T.\r\n1 1098 failed check\r\ndone\r\n.T."),
        "{text:?}"
    );
}

#[test]
fn udf_parameter_setting_preserves_parenthesized_value_arguments() {
    let source = r#"
        a = 1
        SET UDFPARMS TO REFERENCE
        ? increment(a), increment((a)), a
        SET UDFPARMS TO VALUE
        ? increment(a), a
        RETURN
        FUNCTION increment(n)
            n = n + 1
            RETURN n
        ENDFUNC
    "#;
    assert_eq!(output(source), "\r\n2 3 2\r\n3 2");
}

#[test]
fn standard_commands_and_array_instructions_round_trip_through_native_ir() {
    let source = r#"
        DIMENSION values[2]
        values[1] = FLOOR(2.9)
        SET DECIMALS TO 4
        TEXT TO body NOSHOW TEXTMERGE
        <<values(1)>> <<SET("DECIMALS")>>
        ENDTEXT
        ? ALLTRIM(body)
    "#;
    let original = super::HeritageIrV1::compile(source, "main.prg", None).unwrap();
    let bytes = original.to_bytes().unwrap();
    let restored = super::HeritageIrV1::from_bytes(&bytes).unwrap();
    assert_eq!(restored.to_bytes().unwrap(), bytes);
    let mut actual = Vec::new();
    CommandSession::default()
        .run_parsed(
            &restored.diagnostics,
            &restored.program,
            None,
            None,
            &mut actual,
            None,
        )
        .unwrap();
    assert_eq!(actual, output(source).into_bytes());
}

#[test]
fn live_headless_metrics_windows_and_dialogs_use_the_session_profile() {
    assert_eq!(
        output(
            r#"
            ? FONTMETRIC(1), FONTMETRIC(2), FONTMETRIC(3), FONTMETRIC(4)
            ? FONTMETRIC(5), FONTMETRIC(6), FONTMETRIC(7)
            ? FONTMETRIC(1, "Arial", 16), FONTMETRIC(6, "Arial", 16)
            ? FONTMETRIC(8, "Arial", 8, "BI"), FONTMETRIC(9, "Arial", 8, "BI")
            ? SYSMETRIC(1), SYSMETRIC(2), SYSMETRIC(17), SYSMETRIC(23), SYSMETRIC(34)
            ? WCOLS(), WROWS("_SCREEN"), WTITLE(), WEXIST("SCREEN"), WEXIST("absent")
            ? WVISIBLE(""), WVISIBLE("absent"), WOUTPUT(), WONTOP("screen"), EMPTY(WCHILD())
            ? WFONT(1), WFONT(2), WFONT(3), VARTYPE(_SCREEN), VARTYPE(_VFP)
            ? _SCREEN.Width, _SCREEN.Height, _TALLY, _PAGENO, _MLINE
            _SCREEN.Caption = "Updated"
            _SCREEN.Visible = .F.
            ? WTITLE("screen"), WVISIBLE("_SCREEN")
            ? MESSAGEBOX("notice"), MESSAGEBOX("yes?", 4), MESSAGEBOX("no?", 4 + 256)
            ? MESSAGEBOX("cancel?", 3 + 512, "title", 100)
        "#
        ),
        "\r\n13 11 2 2\r\n0 6 12\r\n26 12\r\n700 1\r\n1280 800 778 0 22\r\n120 40 Heritage FoxPro .T. .F.\r\n.T. .F. _SCREEN .T. .T.\r\nArial 8 N O O\r\n1280 800 0 1 0\r\nUpdated .F.\r\n1 6 7\r\n2"
    );
}

#[test]
fn live_mline_updates_the_session_offset() {
    assert_eq!(
        output(
            r#"
            SET MEMOWIDTH TO 8
            memo = "abcd efgh" + CHR(13) + CHR(10) + "last"
            ? MLINE(memo, 1), _MLINE
            ? MLINE(memo, 1, _MLINE), _MLINE
            ? MLINE(memo, 1, _MLINE), _MLINE
        "#
        ),
        "\r\nabcd 5\r\nefgh 11\r\nlast 15"
    );
}

#[test]
fn live_home_and_sys_have_headless_defaults() {
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
        output(
            r#"
            ? HOME(), HOME(0), HOME(1), HOME(2), HOME(4), HOME(7)
            ? SYS(2004) == HOME(1), LEN(SYS(2023)) > 0, SYS(5), SYS(2003)
            firstId = SYS(2015)
            ? LEN(firstId), LEFT(firstId, 1), firstId <> SYS(2015)
            ? EMPTY(GETENV("HERITAGEWARE_UNIT_TEST_MISSING_VARIABLE")), " # " $ SYS(0)
        "#
        ),
        format!(
            "\r\n.{sep} .{sep} .{sep} .{sep}samples{sep} .{sep}graphics{sep} .{sep}appdata{sep}\r\n.T. .T. . .\r\n10 _ .T.\r\n.T. .T."
        )
    );
}

#[test]
fn live_private_reservations_and_public_variables_survive_nested_calls() {
    assert_eq!(
        output(
            r#"
            PUBLIC shared
            PUBLIC ARRAY bits(2)
            ? shared, bits(1)
            shared = 3
            keep = 10
            hidden = 20
            DO nested
            ? shared, bits(2), keep, hidden, TYPE("nestedOnly")
            RELEASE shared, m.bits
            ? TYPE("shared"), TYPE("bits")
            RETURN
            PROCEDURE nested
                PRIVATE ALL LIKE hid*
                PRIVATE m.nestedOnly
                ? TYPE("hidden"), TYPE("nestedOnly"), keep
                hidden = 40
                nestedOnly = 80
                shared = shared + 1
                bits(2) = 5
                DO deeper
                RELEASE ALL EXCEPT nested*
                ? TYPE("hidden"), nestedOnly, keep
            ENDPROC
            PROCEDURE deeper
                PRIVATE ALL EXCEPT keep
                ? TYPE("shared"), TYPE("hidden"), keep
                hidden = 99
            ENDPROC
        "#
        ),
        "\r\n.F. .F.\r\nU U 10\r\nU U 10\r\nU 80 10\r\n4 5 10 20 U\r\nU U"
    );
}

#[test]
fn live_session_commands_keep_and_restore_key_and_set_state() {
    let mut session = CommandSession::default();
    let mut bytes = Vec::new();
    session
        .execute(
            r#"
        ON KEY LABEL F1 ? "first"
        PUSH KEY CLEAR
        ? EMPTY(ON("KEY", "F1"))
        ON KEY LABEL F1 ? "second"
        PUSH KEY
        ON KEY LABEL F1
        ? EMPTY(ON("KEY", "F1"))
        POP KEY
        ? ON("KEY", "f1")
        POP KEY
        ? ON("KEY", "F1")
        POP KEY ALL
        PUSH MENU _MSYSMENU
        POP MENU _MSYSMENU
        SET STATUS BAR OFF
        SET SYSMENU TO DEFAULT
        SET RESOURCE OFF
        SET NOTIFY OFF
        SET ASSERTS ON
        SET EXCLUSIVE OFF
        SET SAFETY OFF
        SET TALK OFF
        SET BELL OFF
        SET ESCAPE OFF
        SET CONFIRM ON
        SET CENTURY ON
        SET EXACT ON
        dir = "relative folder"
        macroPath = '"first path"'
        SET DEFAULT TO (dir)
        SET DEFAULT TO &macroPath
        SET DEFAULT TO (dir)
        SET PATH TO &macroPath
        SET PATH TO ("second" + " path") ADDITIVE
    "#,
            &mut bytes,
        )
        .unwrap();
    session
        .execute(
            r#"
        ? EMPTY(ON("KEY", "F1")), SET("STATUS BAR"), SET("SYSMENU"), SET("RESOURCE"), SET("NOTIFY")
        ? SET("ASSERTS"), SET("EXCLUSIVE"), SET("SAFETY"), SET("TALK"), SET("BELL"), SET("ESCAPE")
        ? SET("CONFIRM"), SET("CENTURY"), SET("EXACT"), SET("DEFAULT"), SET("PATH")
        SET PATH TO
        SET DEFAULT TO
        ? EMPTY(SET("PATH")), EMPTY(SET("DEFAULT"))
        PUBLIC kept
        CLEAR WINDOWS
        CLEAR SCREEN
        CLEAR TYPEAHEAD
        CLEAR DLLS
        CLEAR
        ? TYPE("kept")
        CLEAR MEMORY
        ? TYPE("kept")
    "#,
            &mut bytes,
        )
        .unwrap();
    assert_eq!(bytes,
        b"\r\n.T.\r\n.T.\r\n? \"second\"\r\n? \"first\"\r\n.T. OFF TO DEFAULT OFF OFF\r\nON OFF OFF OFF OFF OFF\r\nON ON ON relative folder first path;second path\r\n.T. .T.\r\nL\r\nU"
    );
}

#[test]
fn live_xml_round_trips_a_cursor_and_appends_to_an_existing_work_area() {
    assert_eq!(
        output(
            r#"
            SET NULL ON
            CREATE CURSOR stock (id I NOT NULL, title C(8), price Y, notes M, whenMade D, ratio B)
            INSERT INTO stock VALUES (1, "<gift>", 2.25, "a & b", {^2026-01-03}, 0.125)
            INSERT INTO stock VALUES (2, .NULL., 8, "refill", {^2026-11-22}, 1.5)
            nbytes = CURSORTOXML("stock", "m.xmlText", 1, 1 + 8, 0, "1")
            ? nbytes = LEN(xmlText), "<![CDATA[a & b]]>" $ xmlText
            ? XMLTOCURSOR(xmlText, "restored"), ALIAS(), RECCOUNT(), FCOUNT()
            ? restored.id, ALLTRIM(restored.title), restored.price, restored.notes, DTOS(restored.whenMade), restored.ratio
            SKIP
            ? restored.id, ISNULL(restored.title), _TALLY
            ? XMLTOCURSOR(xmlText, "restored", 8192), RECCOUNT()
            CLOSE DATA ALL
            ? USED()
            CLOSE TABL ALL
            ? USED()
            CREATE CURSOR other (id I)
            CLOSE ALL
            ? USED()
        "#
        ),
        "\r\n.T. .T.\r\n2 RESTORED 2 6\r\n1 <gift> 2.25 a & b 20260103 0.125\r\n2 .T. 2\r\n2 4\r\n.F.\r\n.F.\r\n.F."
    );
}

#[test]
fn live_native_oop_uses_collection_identity_and_dynamic_member_metadata() {
    assert_eq!(
        output(
            r#"
            items = CREATEOBJECT("Collection")
            recordObject = CREATEOBJECT("Empty")
            ? ADDPROPERTY(recordObject, "label", "first"), ADDPROPERTY(recordObject, "active")
            ? PEMSTATUS(recordObject, "label", 3), PEMSTATUS(recordObject, "label", 4)
            recordObject.label = "changed"
            ? PEMSTATUS(recordObject, "label", 0), PEMSTATUS(recordObject, "missing", 5)
            items.Add(recordObject, "z")
            items.Add("second", "a")
            ? items.Count, items.Item("z").label, items.GetKey(1), items.GetKey("a")
            ? PEMSTATUS(items, "Add", 3), PEMSTATUS(items, "Count", 1)
            items.KeySort = 2
            FOR EACH entry IN items
                ? VARTYPE(entry)
            ENDFOR
            items.Remove("z")
            ? items.Count, REMOVEPROPERTY(recordObject, "label"), PEMSTATUS(recordObject, "label", 5)
            err = CREATEOBJECT("Exception")
            ? err.ErrorNo, EMPTY(err.Message), ISNULL(err.UserValue), PEMSTATUS(err, "Message", 5)
        "#
        ),
        "\r\n.T. .T.\r\nProperty .T.\r\n.T. .F.\r\n2 changed z 2\r\nMethod .T.\r\nC\r\nO\r\n1 .T. .F.\r\n0 .T. .T. .T."
    );
}

#[test]
fn character_count_functions_use_character_positions() {
    let source = r#"
        ? LEFTC("漢字🙂", 2), RIGHTC("漢字🙂", 2), SUBSTRC("甲漢字🙂", 2, 2)
        ? AT_C("漢", "🙂漢字漢", 2), AT_C("a", "A🙂a"), RATC("漢", "🙂漢字漢")
        ? SUBSTRC("漢字🙂", 2), STUFFC("甲乙丙", 2, 1, "🙂"), CHRTRANC("漢字漢", "漢", "🙂")
        ? LENC("漢字🙂"), ISNULL(LEFTC(.NULL., 2))
    "#;
    let program = super::syntax::parse_method(source).unwrap();
    let mut result = Vec::new();
    CommandSession::default()
        .run_parsed(source, &program, None, None, &mut result, None)
        .unwrap();
    assert_eq!(
        String::from_utf8(result).unwrap(),
        "\r\n漢字 字🙂 漢字\r\n4 3 4\r\n字🙂 甲🙂丙 🙂字🙂\r\n3 .T."
    );
}

#[test]
fn parameter_counts_follow_nested_calls_and_restore_after_errors() {
    assert_eq!(
        output(
            r#"
            ? PARAMETERS(), PCOUNT()
            DO outer WITH 42
            ? PARAMETERS(), PCOUNT()
            RETURN
            PROCEDURE outer
                PARAMETERS first, unused
                ? PARAMETERS(), PCOUNT()
                ? nested(1, 2), PARAMETERS(), PCOUNT()
                TRY
                    DO failing WITH 1, 2, 3
                CATCH
                    ? PARAMETERS(), PCOUNT()
                ENDTRY
            ENDPROC
            FUNCTION nested(first, second)
                RETURN PCOUNT()
            ENDFUNC
            PROCEDURE failing(first, second, third)
                ? PARAMETERS(), PCOUNT()
                ERROR "fail"
            ENDPROC
            "#,
        ),
        "\r\n0 0\r\n1 1\r\n2 1 1\r\n3 3\r\n1 1\r\n0 0"
    );
}

#[test]
fn type_queries_resolve_live_values_and_suppress_missing_member_errors() {
    assert_eq!(
        output(
            r#"
            obj = CREATEOBJECT("fixture")
            ? TYPE("obj"), TYPE("obj.child"), TYPE("obj.child.caption"), TYPE("obj.child.visible")
            ? TYPE("obj.number"), TYPE("obj.day"), TYPE("obj.stamp"), TYPE("obj.price")
            ? TYPE("obj.child.missing.deep"), TYPE("obj.absent.deep"), TYPE("missing.path"), TYPE("obj.number.deep")
            ? TYPE("obj.number + 1"), TYPE("obj."), TYPE("m.unset"), TYPE(".NULL.")
            ? TYPE("obj.Bump()"), obj.number
            RETURN
            DEFINE CLASS fixture AS Custom
                ADD OBJECT child AS Custom WITH caption = "visible", visible = .T.
                number = 7
                day = DATE(2024, 4, 3)
                stamp = DATETIME(2024, 4, 3, 1, 2, 3)
                price = CAST(7 AS Y)
                FUNCTION Bump
                    THIS.number = THIS.number + 1
                    RETURN THIS.number
                ENDFUNC
            ENDDEFINE
            "#,
        ),
        "\r\nO O C L\r\nN D T Y\r\nU U U U\r\nN U U X\r\nU 7"
    );
}

#[test]
fn form_methods_preprocess_directives_and_preserve_live_receivers_and_call_counts() {
    use std::sync::Arc;

    use super::{
        FormErrorEvent, FormHost, FormMethod, FormMethodSession, FormObject, FormProperty,
        FormValue, ProceduralState,
        stdlib::math_date::{VfpDate, VfpDateTime},
    };

    #[derive(Default)]
    struct Form(Arc<()>);

    impl FormHost for Form {
        fn identity(&self) -> &Arc<()> {
            &self.0
        }

        fn parent(&self, object: FormObject) -> Option<FormObject> {
            object.0.map(|_| FormObject::ROOT)
        }

        fn child(&self, object: FormObject, name: &str) -> Option<FormObject> {
            (object == FormObject::ROOT && name == "LABEL").then_some(FormObject(Some(0)))
        }

        fn property(&self, _: FormObject, name: &str) -> Result<FormValue, String> {
            match name {
                "CAPTION" => Ok(FormValue::Character("label".into())),
                _ => Err("missing property".into()),
            }
        }

        fn typed_property(&self, object: FormObject, name: &str) -> Result<FormProperty, String> {
            let date = VfpDate::new(2024, 1, 2).unwrap();
            Ok(match name {
                "DAY" => FormProperty::Date(date),
                "STAMP" => FormProperty::DateTime(VfpDateTime::new(date, 1).unwrap()),
                "PRICE" => FormProperty::Currency(1),
                _ => FormProperty::Scalar(self.property(object, name)?),
            })
        }

        fn set_property(&mut self, _: FormObject, _: &str, _: FormValue) -> Result<(), String> {
            Err("unexpected property assignment".into())
        }

        fn method(&mut self, _: FormObject, name: &str) -> Result<Option<FormMethod>, String> {
            assert_eq!(name, "UPDATE");
            FormMethod::compile("LPARAMETERS first, second\nRETURN PARAMETERS()".into())
                .map(Some)
                .map_err(|error| error.to_string())
        }

        fn native_method(
            &mut self,
            _: FormObject,
            _: &str,
            _: &[FormValue],
        ) -> Result<bool, String> {
            Ok(false)
        }

        fn released(&self) -> bool {
            false
        }
    }

    let method = FormMethod::compile(
        r#"LPARAMETERS code
#DEFINE MSG_LOC "ready"
#IF 2 > 1
? MSG_LOC, PARAMETERS(), PCOUNT()
#ELSE
unsupported syntax
#ENDIF
#UNDEF MSG_LOC
? TYPE("MSG_LOC"), TYPE("THIS"), TYPE("THIS.Label"), TYPE("THISFORM.Label.Caption")
? TYPE("THIS.missing.child"), TYPE("THIS.Label.missing.child"), TYPE("THISFORM.MyProp")
? TYPE("THIS.Label.Day"), TYPE("THIS.Label.Stamp"), TYPE("THIS.Label.Price")
? THIS.Update(1, 2), PCOUNT()
"#
        .into(),
    )
    .unwrap();
    let mut state = ProceduralState::default();
    let mut bytes = Vec::new();
    method
        .run_in_session(
            "Error",
            Some(FormErrorEvent {
                code: 12,
                method: "Init",
                line: 2,
            }),
            false,
            FormObject::ROOT,
            FormMethodSession {
                procedural: &mut state,
                host: None,
                output: &mut bytes,
                objects: &mut Form::default(),
            },
        )
        .unwrap();
    assert_eq!(bytes, b"\r\nready 3 3\r\nU O O C\r\nU U U\r\nD T Y\r\n2 3");

    let error = |source: &str| match FormMethod::compile(source.into()) {
        Ok(_) => panic!("expected a form method diagnostic"),
        Err(error) => error,
    };
    assert_eq!(error("#DEFINE X 1\n\nIF").line(), 3);
    assert_eq!(error("\n#IF .T.\n? 1").line(), 2);
}

#[test]
fn prg_child_methods_inherit_overrides_and_execute_with_the_child_receiver() {
    assert_eq!(
        output(
            r#"
            obj = CREATEOBJECT("derived")
            obj.child.Click(4)
            ? obj.child.value, obj.child.Score()
            RETURN
            DEFINE CLASS item AS Custom
                value = 0
                PROCEDURE Click(n)
                    THIS.value = n
                ENDPROC
            ENDDEFINE
            DEFINE CLASS panel AS Custom
                ADD OBJECT child AS item
                PROCEDURE child.Click(n)
                    DODEFAULT(n + 1)
                ENDPROC
                FUNCTION child.Score
                    RETURN THIS.value * 2
                ENDFUNC
            ENDDEFINE
            DEFINE CLASS derived AS panel
                PROCEDURE child.Click(n)
                    DODEFAULT(n + 2)
                ENDPROC
            ENDDEFINE
            "#,
        ),
        "\r\n7 14"
    );
}

#[test]
fn declared_dll_aliases_round_trip_and_report_a_safe_stub_call() {
    let source = r#"
        DECLARE SetWindowLong IN Win32Api AS _Sol_SetWindowLong INTEGER, INTEGER, INTEGER
        DECLARE INTEGER GetTickCount IN kernel32
        DECLARE SendMessage IN user32 SHORT code, LONG handle, SINGLE amount, DOUBLE rate, STRING @text, OBJECT, VARIANT
        buffer = "initial"
        ? _Sol_SetWindowLong(1, 2, 0x00080000), GetTickCount(), SendMessage(,,,, @m.buffer, ,), 0XFF, buffer
    "#;
    let program = super::HeritageIrV1::compile(source, "dll.prg", None).unwrap();
    let bytes = program.to_bytes().unwrap();
    let program = super::HeritageIrV1::from_bytes(&bytes).unwrap();
    let mut output = Vec::new();
    CommandSession::default()
        .run_parsed(
            &program.diagnostics,
            &program.program,
            None,
            None,
            &mut output,
            None,
        )
        .unwrap();
    assert_eq!(output, b"\r\n0 0 0 255 initial");
}

#[test]
fn vfp9_explicit_references_follow_the_caller_through_routines_and_methods() {
    let source = r#"
        LOCAL amount
        LOCAL ARRAY values
        amount = 2
        values(1) = 10
        DO increment WITH @m.amount
        Adjust(@amount, @m.values)
        adjust(100, values)
        counter = CREATEOBJECT("Counter", @amount)
        counter.Advance(@m.amount)
        ? amount, values(1)
        RETURN

        PROCEDURE increment(value)
            value = value + 1
        ENDPROC

        FUNCTION adjust(value, items)
            value = value + 2
            items(1) = items(1) + value
        ENDFUNC

        DEFINE CLASS Counter AS Custom
            PROCEDURE Init(value)
                value = value + 3
            ENDPROC
            PROCEDURE Advance(value)
                DO increment WITH @value
            ENDPROC
        ENDDEFINE
    "#;
    assert_eq!(output(source), "\r\n9 15");

    let compiled = super::HeritageIrV1::compile(source, "references.prg", None).unwrap();
    let compiled = super::HeritageIrV1::from_bytes(&compiled.to_bytes().unwrap()).unwrap();
    let mut bytes = Vec::new();
    CommandSession::default()
        .run_parsed(
            &compiled.diagnostics,
            &compiled.program,
            None,
            None,
            &mut bytes,
            None,
        )
        .unwrap();
    assert_eq!(bytes, b"\r\n9 15");
}

#[test]
fn vfp9_bare_calls_preserve_array_assignments_and_accept_builtin_reference_operands() {
    assert_eq!(
        output(
            r#"
            PARAMETERS()
            SYS(2333, 0)
            CREATE CURSOR stock (id I, name C(10))
            AFIELDS(@fields)
            LOCAL ARRAY values(2), SYS(1)
            values(1) = 9
            values(2) = 4
            SYS(1) = 8
            ASORT(@values)
            MESSAGEBOX("Hello")
            recordObject = CREATEOBJECT("Empty")
            ADDPROPERTY(recordObject, "Name", "Sample")
            BINDEVENT(recordObject, "Name", recordObject, "Changed")
            SET("EXACT")
            ? fields(2, 1), values(1), values(2), m.SYS(1), recordObject.Name
            "#
        ),
        "\r\nNAME 4 9 8 Sample"
    );

    assert_eq!(
        output(
            r#"
            DECLARE INTEGER FillBuffer IN systemlib STRING @buffer
            buffer = "initial"
            ? FillBuffer(@m.buffer), buffer
            "#,
        ),
        "\r\n0 initial"
    );
}

#[test]
fn vfp9_scope_resolution_calls_the_named_ancestor_and_native_form_methods() {
    let source = r#"
        oForm = CREATEOBJECT("Dialog")
        ? oForm.Visible
        oForm.Show(1)
        oForm.Move(10, 20, 30, 40)
        oForm.AddProperty("message", "ready")
        oForm.AddObject("child", "ChildControl")
        oForm.SetAll("Caption", "changed", "ChildControl")
        oForm.Refresh()
        oForm.SetFocus()
        ? oForm.Visible, oForm.Left, oForm.Height, oForm.message, oForm.child.Caption
        n = 1
        ? oForm.Calculate(@m.n), n
        oForm.Hide()
        oForm.Show()
        oForm.Release()
        ? oForm.Visible
        RETURN

        DEFINE CLASS BaseDialog AS Form
            PROCEDURE Calculate(n)
                n = n + 2
                RETURN n
            ENDPROC
        ENDDEFINE

        DEFINE CLASS IntermediateDialog AS BaseDialog
            PROCEDURE Calculate(n)
                RETURN 99
            ENDPROC
        ENDDEFINE

        DEFINE CLASS Dialog AS IntermediateDialog
            PROCEDURE Calculate(n)
                Form::Activate()
                RETURN BaseDialog::Calculate(@n)
            ENDPROC
        ENDDEFINE

        DEFINE CLASS ChildControl AS Custom
            Caption = "initial"
        ENDDEFINE
    "#;
    assert_eq!(
        output(source),
        "\r\n.F.\r\n.T. 10 40 ready changed\r\n3 3\r\n.F."
    );
}

#[test]
fn vfp9_select_into_array_retains_types_and_skips_an_empty_result() {
    assert_eq!(
        output(
            r#"
            CREATE CURSOR stock (id I, caption V(8), price Y, optional C(2) NULL)
            INSERT INTO stock VALUES (2, "Second", 1.5, .NULL.)
            INSERT INTO stock VALUES (1, "First", 3.5, "ok")
            LOCAL ARRAY captured
            SELECT id, caption, price, optional FROM stock ORDER BY id INTO ARRAY captured
            ? _TALLY, ALEN(captured, 1), ALEN(captured, 2), ALIAS()
            ? captured(1,1), ALLTRIM(captured(1,2)), VARTYPE(captured(1,3)), ISNULL(captured(2,4))
            SELECT id FROM stock WHERE id < 0 INTO ARRAY captured
            ? _TALLY, ALEN(captured, 2), captured(2,1)
            "#
        ),
        "\r\n2 2 4 STOCK\r\n1 First Y .T.\r\n0 4 2"
    );
}

#[test]
fn vfp9_extended_cursor_fields_use_supported_storage_types() {
    assert_eq!(
        output(
            r#"
            CREATE CURSOR fields_test (g G, b B, f F, v V(10), t T, q Q(6), w W)
            INSERT INTO fields_test VALUES ("memo", 2.5, 14, "value", DATETIME(2024,1,2,3,4,5), "bytes", "blob")
            AFIELDS(schema)
            ? FCOUNT(), schema(1,2), schema(2,2), schema(3,2), schema(4,3), schema(5,2)
            ? g, b, f, ALLTRIM(v), HOUR(t), ALLTRIM(q), w
            "#
        ),
        "\r\n7 M B N 10 T\r\nmemo 2.5 14 value 3 bytes blob"
    );
}

#[test]
fn vfp9_array_declarations_set_options_and_headless_application_members() {
    assert_eq!(
        output(
            r#"
            LOCAL ARRAY localValues
            PRIVATE ARRAY privateValues
            PUBLIC ARRAY publicValues
            PUBLIC ARRAY prior(2)
            prior(2) = 9
            EXTERNAL ARRAY prior, unspecified
            ? ALEN(localValues), ALEN(privateValues), ALEN(publicValues), prior(2), TYPE("unspecified")
            SET PALETTE OFF
            SET CLOCK STATUS
            SET SCOREBOARD ON
            SET DOHISTORY OFF
            SET COMPATIBLE FOXPLUS
            SET COMPATIBLE DB4
            SET CARRY ON
            SET SKIP TO stock
            SET FIELDS TO id, price
            SET FIELDS OFF
            SET TOPIC TO "Working with cursors"
            SET COLOR TO W/B
            ? SET("PALETTE"), SET("CLOCK"), SET("SCOREBOARD"), SET("DOHISTORY"), SET("COMPATIBLE"), SET("CARRY")
            ? SET("SKIP"), SET("FIELDS"), SET("FIELDS",1), SET("COLOR")
            ? JUSTFNAME(_VFP.FullName), _VFP.DefaultFilePath, _VFP.ServerName, _VFP.Version
            ? _VFP.Caption, _VFP.Visible, _VFP.StatusBar, GETCOLOR(), GETCOLOR(27), GETCOLOR("none")
            "#
        ),
        format!(
            "\r\n1 1 1 9 U\r\nOFF STATUS ON OFF DB4 ON\r\nstock OFF id, price TO W/B\r\nheritage-foxpro{} . Heritage FoxPro 9.0\r\nHeritage FoxPro .T. .T. 0 27 0",
            std::env::consts::EXE_SUFFIX
        )
    );
}

#[test]
fn vfp9_compiled_form_receivers_resolve_collections_and_formset_members() {
    use std::sync::Arc;

    use super::{FormHost, FormMethod, FormMethodSession, FormObject, FormValue, ProceduralState};

    #[derive(Default)]
    struct Form {
        identity: Arc<()>,
        released: bool,
        width: Option<f64>,
        payload_is_null: bool,
        nodes_calls: Vec<String>,
    }

    impl FormHost for Form {
        fn identity(&self) -> &Arc<()> {
            &self.identity
        }

        fn parent(&self, object: FormObject) -> Option<FormObject> {
            object.0.map(|_| FormObject::ROOT)
        }

        fn child(&self, object: FormObject, name: &str) -> Option<FormObject> {
            match (object.0, name) {
                (None, "PGF1") => Some(FormObject(Some(0))),
                (None, "GRD1") => Some(FormObject(Some(1))),
                (None, "__index_controls_1") => Some(FormObject(Some(2))),
                (None, "OPT1") => Some(FormObject(Some(3))),
                (None, "OLETREE") => Some(FormObject(Some(7))),
                (None, "OLEIMAGES") => Some(FormObject(Some(8))),
                (Some(7), "NODES") => Some(FormObject(Some(7))),
                (Some(0), "__index_pages_1") => Some(FormObject(Some(4))),
                (Some(1), "__index_columns_1") => Some(FormObject(Some(5))),
                (Some(3), "Option1") => Some(FormObject(Some(6))),
                _ => None,
            }
        }

        fn property(&self, object: FormObject, name: &str) -> Result<FormValue, String> {
            match (object.0, name) {
                (None, "CAPTION") => Ok(FormValue::Character("root".into())),
                (Some(2), "ENABLED") => Ok(FormValue::Logical(true)),
                (Some(2), "BASECLASS") => Ok(FormValue::Character("commandbutton".into())),
                (Some(7 | 8), "BASECLASS") => Ok(FormValue::Character("olecontrol".into())),
                (None, "AICON" | "MYBUTTONS") => Ok(FormValue::Logical(false)),
                (Some(4), "CAPTION") => Ok(FormValue::Character("page".into())),
                (Some(5), "WIDTH") => Ok(FormValue::Number(self.width.unwrap_or(20.0))),
                (Some(6), "CAPTION") => Ok(FormValue::Character("option".into())),
                _ => Err(format!("unexpected property {name}")),
            }
        }

        fn set_property(
            &mut self,
            object: FormObject,
            name: &str,
            value: FormValue,
        ) -> Result<(), String> {
            match (object.0, name, value) {
                (None, "PAYLOAD", FormValue::Null) => self.payload_is_null = true,
                (Some(5), "WIDTH", FormValue::Number(width)) => self.width = Some(width),
                _ => return Err(format!("unexpected assignment to {name}")),
            }
            Ok(())
        }

        fn method(&mut self, _: FormObject, name: &str) -> Result<Option<FormMethod>, String> {
            if name == "CHANGE" {
                return FormMethod::compile("LPARAMETERS n\nn = n + 1".into())
                    .map(Some)
                    .map_err(|error| error.to_string());
            }
            Ok(None)
        }

        fn native_method(
            &mut self,
            object: FormObject,
            name: &str,
            args: &[FormValue],
        ) -> Result<bool, String> {
            if object == FormObject(Some(7)) {
                match (name, args) {
                    (
                        "nodes_add",
                        [
                            FormValue::Logical(false),
                            FormValue::Number(1.0),
                            FormValue::Character(key),
                            FormValue::Character(title),
                            FormValue::Logical(false),
                            FormValue::Logical(false),
                        ],
                    ) if key.as_ref() == "k" && title.as_ref() == "Title" => {}
                    ("nodes_clear", []) => {}
                    _ => return Err(format!("unexpected tree call {name} {args:?}")),
                }
                self.nodes_calls.push(name.into());
                return Ok(true);
            }
            self.released = object == FormObject::ROOT && name == "RELEASE";
            Ok(self.released)
        }

        fn released(&self) -> bool {
            self.released
        }
    }

    let method = FormMethod::compile(
        r#"
        LOCAL ARRAY data
        THISFORMSET.Payload = m.data
        THIS.grd1.Columns[1].Width = 42
        THIS.aIcon[1,2] = "image"
        THIS.aIcon[2,3] = "other"
        DIMENSION THIS.myButtons[ALEN(THIS.myButtons) + 1]
        i = 1
        THIS.myButtons[i] = THIS.Controls[m.i]
        DECLARE TickCount IN Win32Api
        n = 6
        THIS.Change(@m.n)
        ? DODEFAULT(n), Form::Activate(), n
        ? THISFORMSET.Caption, THIS.pgf1.Pages(1).Caption, THIS.grd1.Columns(1).Width
        ? THIS.Controls(1).Enabled, THIS.opt1.Buttons[1].Caption
        ? THIS.aIcon[1,2], THIS.aIcon[2,3], THIS.myButtons[1].BaseClass, VARTYPE(THIS.myButtons[1])
        o = THIS.oleTree.Object
        o.ImageList = THIS.oleImages
        o.nodes.clear()
        oNode = o.nodes.add(, 1, "k", "Title", ,)
        oNode.Image = "img"
        oNode.Tag = "tag"
        oNode.Expanded = .T.
        o.Sorted = .T.
        o.SelectedItem = oNode
        ? VARTYPE(o.ImageList), o.SelectedItem.Image, o.Sorted, oNode.Key, oNode.Text, oNode.Tag, oNode.Expanded
        "#
        .into(),
    )
    .unwrap();
    let mut form = Form::default();
    let mut bytes = Vec::new();
    let mut procedural = ProceduralState::default();
    method
        .run_in_session(
            "Activate",
            None,
            false,
            FormObject::ROOT,
            FormMethodSession {
                procedural: &mut procedural,
                host: None,
                output: &mut bytes,
                objects: &mut form,
            },
        )
        .unwrap();
    let activate = FormMethod::compile(
        "? THIS.myButtons(1).BaseClass, ALEN(THIS.myButtons), TickCount()\nTHISFORMSET.Release()"
            .into(),
    )
    .unwrap();
    activate
        .run_in_session(
            "Activate",
            None,
            false,
            FormObject::ROOT,
            FormMethodSession {
                procedural: &mut procedural,
                host: None,
                output: &mut bytes,
                objects: &mut form,
            },
        )
        .unwrap();
    assert_eq!(bytes, b"\r\n.T. .T. 7\r\nroot page 42\r\n.T. option\r\nimage other commandbutton O\r\nO img .T. k Title tag .T.\r\ncommandbutton 2 0");
    assert_eq!(form.nodes_calls, ["nodes_clear", "nodes_add"]);
    assert!(form.released);
    assert!(form.payload_is_null);
}

#[test]
fn vfp9_form_host_indexed_properties_support_both_subscript_forms() {
    use std::sync::Arc;

    use super::{FormHost, FormMethod, FormMethodSession, FormObject, FormValue, ProceduralState};

    #[derive(Default)]
    struct ListBox {
        identity: Arc<()>,
        selected: [bool; 2],
    }

    impl FormHost for ListBox {
        fn identity(&self) -> &Arc<()> {
            &self.identity
        }

        fn parent(&self, _: FormObject) -> Option<FormObject> {
            None
        }

        fn child(&self, _: FormObject, _: &str) -> Option<FormObject> {
            None
        }

        fn property(&self, _: FormObject, name: &str) -> Result<FormValue, String> {
            Err(format!("unknown property {name}"))
        }

        fn set_property(&mut self, _: FormObject, name: &str, _: FormValue) -> Result<(), String> {
            Err(format!("unknown property {name}"))
        }

        fn indexed_property(
            &self,
            _: FormObject,
            name: &str,
            index: usize,
        ) -> Result<Option<FormValue>, String> {
            match name {
                "SELECTED" => self
                    .selected
                    .get(index - 1)
                    .copied()
                    .map(FormValue::Logical),
                "LIST" => ["first", "second"]
                    .get(index - 1)
                    .map(|text| FormValue::Character((*text).into())),
                _ => return Ok(None),
            }
            .map(Some)
            .ok_or_else(|| "list index out of range".into())
        }

        fn set_indexed_property(
            &mut self,
            _: FormObject,
            name: &str,
            index: usize,
            value: FormValue,
        ) -> Result<bool, String> {
            if name != "SELECTED" {
                return Ok(false);
            }
            let FormValue::Logical(selected) = value else {
                return Err("selection must be logical".into());
            };
            *self
                .selected
                .get_mut(index - 1)
                .ok_or("list index out of range")? = selected;
            Ok(true)
        }

        fn method(&mut self, _: FormObject, _: &str) -> Result<Option<FormMethod>, String> {
            Ok(None)
        }

        fn native_method(
            &mut self,
            _: FormObject,
            _: &str,
            _: &[FormValue],
        ) -> Result<bool, String> {
            Ok(false)
        }

        fn released(&self) -> bool {
            false
        }
    }

    let method = FormMethod::compile(
        r#"
        THIS.Selected(1) = .T.
        THIS.Selected[2] = .T.
        ? THIS.Selected[1], THIS.Selected(2), THIS.List(1), THIS.List[2]
        TRY
            THIS.Selected[0] = .F.
        CATCH TO failure
            ? failure.ErrorNo
        ENDTRY
        DIMENSION THIS.Selected[1]
        THIS.Selected(1) = "local"
        ? THIS.Selected(1)
        "#
        .into(),
    )
    .unwrap();
    let mut form = ListBox::default();
    let mut bytes = Vec::new();
    method
        .run_in_session(
            "Init",
            None,
            false,
            FormObject::ROOT,
            FormMethodSession {
                procedural: &mut ProceduralState::default(),
                host: None,
                output: &mut bytes,
                objects: &mut form,
            },
        )
        .unwrap();
    assert_eq!(bytes, b"\r\n.T. .T. first second\r\n1234\r\nlocal");
    assert_eq!(form.selected, [true, true]);
}

#[test]
fn vfp9_omitted_call_arguments_and_headless_builtins() {
    assert_eq!(
        output(
            r#"
            SET DATE ANSI
            SET CENTURY ON
            ? describe(,1,"k","t",), describe(,, "L1", "L1"), describe()
            ? TRANS(25), TRANS(12, "@L 9999"), INKEY(), INKEY(3, "H")
            ? DTOC(DATETIME(2026, 2, 9, 17, 30, 59)), DTOC(DATETIME(), 1) == DTOC(DATE(), 1)
            RETURN
            FUNCTION describe(a, b, c, d, e)
                RETURN TRANS(PCOUNT()) + ":" + TRANS(a) + ":" + TRANS(b) + ":" + TRANS(c) + ":" + TRANS(d) + ":" + TRANS(e)
            ENDFUNC
            "#,
        ),
        "\r\n5:.F.:1:k:t:.F. 4:.F.:.F.:L1:L1:.F. 0:.F.:.F.:.F.:.F.:.F.\r\n25 0012 0 0\r\n2026.02.09 .T."
    );
}

#[test]
fn vfp9_object_array_properties_support_both_subscript_forms() {
    let source = r#"
        obj = CREATEOBJECT("samples")
        obj.Populate()
        ? obj.icons[1,2], obj.icons(2,1), ALEN(obj.icons, 2), TYPE("obj.items[1]")
        RETURN
        DEFINE CLASS samples AS Custom
            PROCEDURE Populate
                DIMENSION THIS.icons[2,2], THIS.items(1)
                THIS.icons[1,2] = "second"
                STORE "third" TO THIS.icons(2,1)
                THIS.items(1) = 8
                DIMENSION THIS.items[ALEN(THIS.items) + 1]
                ? THIS.items[1], VARTYPE(THIS.items[2])
            ENDPROC
        ENDDEFINE
    "#;
    assert_eq!(output(source), "\r\n8 L\r\nsecond third 2 N");
}

#[test]
fn vfp9_form_members_keep_live_values_and_accept_array_destinations() {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::{FormHost, FormMethod, FormMethodSession, FormObject, FormValue, ProceduralState};

    struct Form {
        identity: Arc<()>,
        properties: HashMap<String, FormValue>,
    }

    impl FormHost for Form {
        fn source_path(&self) -> Option<&str> {
            Some("forms/dialog.scx")
        }

        fn identity(&self) -> &Arc<()> {
            &self.identity
        }

        fn parent(&self, _: FormObject) -> Option<FormObject> {
            None
        }

        fn child(&self, _: FormObject, _: &str) -> Option<FormObject> {
            None
        }

        fn property(&self, _: FormObject, name: &str) -> Result<FormValue, String> {
            self.properties
                .get(name)
                .cloned()
                .ok_or_else(|| format!("unknown form property {name}"))
        }

        fn set_property(
            &mut self,
            _: FormObject,
            name: &str,
            value: FormValue,
        ) -> Result<(), String> {
            *self
                .properties
                .get_mut(name)
                .ok_or_else(|| format!("unknown form property {name}"))? = value;
            Ok(())
        }

        fn method(&mut self, _: FormObject, _: &str) -> Result<Option<FormMethod>, String> {
            Ok(None)
        }

        fn native_method(
            &mut self,
            _: FormObject,
            _: &str,
            _: &[FormValue],
        ) -> Result<bool, String> {
            Ok(false)
        }

        fn released(&self) -> bool {
            false
        }
    }

    let mut form = Form {
        identity: Arc::new(()),
        properties: HashMap::from([
            ("CAPTION".into(), FormValue::Character("Dialog".into())),
            ("OOBJ".into(), FormValue::Null),
            ("REFERENCE".into(), FormValue::Null),
            ("PAYLOAD".into(), FormValue::Null),
        ]),
    };
    let mut procedural = ProceduralState::default();
    let mut bytes = Vec::new();
    let mut run = |source: &str, form: &mut Form| {
        FormMethod::compile(source.into())
            .unwrap()
            .run_in_session(
                "Activate",
                None,
                false,
                FormObject::ROOT,
                FormMethodSession {
                    procedural: &mut procedural,
                    host: None,
                    output: &mut bytes,
                    objects: form,
                },
            )
            .unwrap();
    };
    run(
        r#"
        THIS.oObj = CREATEOBJECT("Collection")
        THIS.oObj.Add("entry")
        THIS.reference = THIS
        LOCAL ARRAY payload[1]
        payload[1] = 19
        THIS.payload = m.payload
        ? THIS.oObj.Count, THIS.reference.Caption, THIS.payload[1], VARTYPE(THIS.myButtons[1])
        ? SYS(1271, THISFORM), SYS(1271, THIS.oObj)
        CREATE CURSOR stock (id I, title C(10))
        INSERT INTO stock VALUES (2, "second")
        INSERT INTO stock VALUES (1, "first")
        ? AFIELDS(THIS.aStruct), THIS.aStruct[1,1], AUSED(THIS.aUsed), THIS.aUsed[1,1]
        ? AMEMBERS(THIS.aProps, THIS) > 0, ASCAN(THIS.aProps, "CAPTION") > 0
        ? AMEMBERS(THIS.aObjects, THIS, 2), THIS.aObjects[1], AMEMBERS(THIS.aCollection, THIS.oObj) > 0
        SELECT id, title FROM stock ORDER BY id INTO ARRAY THISFORM . aRows NOFILTER
        ? _TALLY, ALEN(THIS.aRows, 2), ALLTRIM(THIS.aRows[1,2])
        SELECT id FROM stock WHERE id < 0 INTO ARRAY THIS.aRows
        ? _TALLY, ALEN(THIS.aRows, 2), THIS.aRows[2,1]
        ? ALINES(THIS.aLines, "c" + CHR(10) + "a" + CHR(10) + "b"), ASORT(THIS.aLines), ASCAN(THIS.aLines, "b")
        ? ACOPY(THIS.aLines, THIS.aCopy), ADEL(THIS.aCopy, 1), AINS(THIS.aCopy, 2), THIS.aCopy[1], VARTYPE(THIS.aCopy[2])
        ? ACOPY(THIS.aLines, THISFORM.aLines, 1, 2, 2), THIS.aLines[2], THIS.aLines[3]
        "#,
        &mut form,
    );
    assert!(matches!(form.properties["OOBJ"], FormValue::Null));
    assert!(matches!(form.properties["REFERENCE"], FormValue::Null));
    assert!(matches!(form.properties["PAYLOAD"], FormValue::Null));
    run(
        r#"
        ? THIS.oObj.Item(1), THIS.aRows[1,1], ALEN(THIS.myButtons)
        THIS.oObj = "replaced"
        THIS.payload = .NULL.
        ? THIS.oObj, ISNULL(THIS.payload)
        "#,
        &mut form,
    );
    let mut other_form = Form {
        identity: Arc::new(()),
        properties: HashMap::from([("OOBJ".into(), FormValue::Null)]),
    };
    run(
        "? ISNULL(THIS.oObj), VARTYPE(THIS.myButtons[1])",
        &mut other_form,
    );
    assert_eq!(bytes, b"\r\n1 Dialog 19 L\r\nforms/dialog.scx .F.\r\n2 ID 1 STOCK\r\n.T. .T.\r\n2 OOBJ .T.\r\n2 2 first\r\n0 2 2\r\n3 1 2\r\n3 1 1 b L\r\n2 a b\r\nentry 1 1\r\nreplaced .T.\r\n.T. L");
}

#[test]
fn vfp9_dll_declarations_can_break_before_the_library_clause_in_class_methods() {
    let source = r#"
        DECLARE values[2], ;
            numbers[1]
        values[2] = 5
        numbers[1] = 6
        instance = CREATEOBJECT("Example")
        ? instance.CallApi(), values[2], numbers[1]
        RETURN
        DEFINE CLASS Example AS Custom
            PROTECTED nKey = 7
            HIDDEN nMarker = 2
            PROTECTED nKey, nMarker
            PROCEDURE CallApi
                RETURN THIS.GetValue() + THIS.ApiCode()
            ENDPROC
            PROTECTED PROCEDURE GetValue
                RETURN THIS.nKey + THIS.nMarker
            ENDPROC
            HIDDEN FUNCTION ApiCode
                DECLARE INTEGER mciSendString ;
                    IN WinMM.DLL AS sendCommand STRING cCmd, ;
                    STRING @cRet, INTEGER nLen, INTEGER hInst
                DECLARE getMessage IN ;
                    user32.dll @STRING text, INTEGER size
                buffer = "initial"
                RETURN sendCommand("status", @buffer, 16, 0) + getMessage(@buffer, 16)
            ENDFUNC
        ENDDEFINE
    "#;
    assert_eq!(output(source), "\r\n9 5 6");
}

#[test]
fn vfp9_headless_cursor_commands_operators_and_date_textbox_values() {
    assert_eq!(
        output(
            r#"
        WAIT CLEAR
        ? EMPTY(SYS(2002)), EMPTY(SYS(2002, 1)), SYS(1271, CREATEOBJECT("Custom"))
        ? 2 => 2, 2 =< 2, 3 =< 2, 1 => 2
        SET DATE AMERICAN
        SET CENTURY OFF
        ? "[" + DTOC("") + "]", DTOC("{}") == DTOC({}), DTOC(.F., 1) == SPACE(8)
        ? DTOC("{^2026-01-15}"), DTOC("{^2026-01-15}", 1), DTOC(DATETIME(2026, 1, 15, 8, 30, 0), 1)
        "#
        ),
        "\r\n.T. .T. .F.\r\n.T. .T. .F. .F.\r\n[  /  /  ] .T. .T.\r\n01/15/26 20260115 20260115"
    );
}
