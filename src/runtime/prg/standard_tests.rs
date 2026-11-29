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
