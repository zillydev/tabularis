use super::stmt_classify::{
    find_first_top_level_object_keyword, is_single_statement, is_text_protocol_stmt,
    may_switch_database, session_effect,
};
use crate::drivers::pinned_sessions::SessionEffect;

#[test]
fn a_session_change_is_told_from_other_settings() {
    for sql in [
        "SET@@foreign_key_checks=0",
        "SET GLOBAL a = 1, SESSION b = 2",
        "SET GLOBAL a = 1, @@sql_mode = ''",
        "CREATE TEMPORARY TABLE users (id INT)",
        "create or\nreplace temporary table users (id int)",
        "USE staging",
        "use`staging`;",
        "# note\nSET sql_mode = ''",
        "/* a; b */ USE staging",
        "-- step 1; relax\nSET sql_mode = ''; SET @a = 1",
        "SET SESSION foreign_key_checks = 0",
        "SET @@session.time_zone = '+00:00'",
        "SET NAMES latin1",
        "SET autocommit=0",
        "SET @skip_audit = 1",
    ] {
        assert_eq!(session_effect(sql), SessionEffect::Setting, "{sql}");
    }
    for sql in [
        "CALL refresh()",
        "/*!40014 SET @OLD=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */",
        "-- /*!40101 SET NAMES utf8 */\nDELETE FROM t",
        "SET @a = next_number()",
        "SELECT @a := 1",
        "SELECT id INTO @a FROM t",
        "SELECT GET_LOCK('x', 1)",
        "FLUSH TABLES t WITH READ LOCK",
        "XA START 'x'",
        "DROP DATABASE app; CREATE DATABASE app",
        "USE staging; DELETE FROM users",
        r"SELECT '\'; USE staging; -- '",
    ] {
        assert_eq!(session_effect(sql), SessionEffect::Unknown, "{sql}");
    }
    for sql in [
        "",
        "-- only a note; nothing else",
        "SET GLOBAL a = 1, b = 2",
        "SET GLOBAL\n max_connections = 10",
        "CREATE TABLE temporary_users (id INT)",
        "SET PASSWORD = 'x'",
        "SET STATEMENT max_statement_time = 1 FOR SELECT 1",
        "SELECT * FROM t USE INDEX (a)",
        "(SELECT 1) UNION (SELECT 2)",
        "UPDATE t SET a = '; USE staging'",
    ] {
        assert_eq!(session_effect(sql), SessionEffect::None, "{sql}");
    }
}

#[test]
fn find_first_top_level_object_keyword_skips_current_user_parentheses() {
    let stmt = "CURRENT_USER() FUNCTION sociedades_total() RETURNS INT RETURN 1";

    assert_eq!(
        find_first_top_level_object_keyword(stmt),
        Some("FUNCTION sociedades_total() RETURNS INT RETURN 1")
    );
}

#[test]
fn find_first_top_level_object_keyword_stops_at_view_before_body_keywords() {
    let stmt =
        "'root' @ 'localhost' VIEW v AS SELECT 'PROCEDURE' AS word UNION SELECT 'FUNCTION' AS word";

    assert_eq!(
        find_first_top_level_object_keyword(stmt),
        Some("VIEW v AS SELECT 'PROCEDURE' AS word UNION SELECT 'FUNCTION' AS word")
    );
}

#[test]
fn routes_repeated_whitespace_definer_routines_through_text_protocol() {
    for sql in [
        "CREATE  DEFINER=`root`@`localhost` PROCEDURE sociedades_close() SELECT 1;",
        "CREATE OR  REPLACE DEFINER=`root`@`localhost` FUNCTION sociedades_total() RETURNS INT RETURN 1;",
        "CREATE OR REPLACE  DEFINER=`root`@`localhost` FUNCTION sociedades_total() RETURNS INT RETURN 1;",
    ] {
        assert!(
            is_text_protocol_stmt(sql),
            "expected repeated-whitespace definer routine to route through text protocol: {sql}"
        );
    }
}

#[test]
fn keeps_repeated_whitespace_definer_views_out_of_text_protocol() {
    for sql in [
        "CREATE  DEFINER=`root`@`localhost` VIEW v AS SELECT 'PROCEDURE' AS word",
        "CREATE OR  REPLACE DEFINER=`root`@`localhost` VIEW v AS SELECT 'FUNCTION' AS word",
        "CREATE OR REPLACE  DEFINER=`root`@`localhost` VIEW v AS SELECT routine_name FROM routines",
    ] {
        assert!(
            !is_text_protocol_stmt(sql),
            "repeated-whitespace definer view must not route through text protocol: {sql}"
        );
    }
}

#[test]
fn leading_hash_comments_are_skipped() {
    assert!(is_text_protocol_stmt("# start\nSTART TRANSACTION"));
    assert!(is_text_protocol_stmt("#a\n-- b\nCOMMIT"));
    assert!(!is_text_protocol_stmt("# note\nSELECT 1"));
}

#[test]
fn is_single_statement_accepts_a_text_without_separators() {
    for sql in [
        "SELECT * FROM `items` LIMIT 501 OFFSET 0",
        "SELECT 1",
        "UPDATE t SET a = 'x' WHERE id = 1",
        "SHOW TABLES /* note */",
    ] {
        assert!(is_single_statement(sql), "{sql}");
    }
}

#[test]
fn is_single_statement_sets_trailing_terminators_aside() {
    for sql in ["SELECT 1;", "SELECT 1 ;\n", "SELECT 1;;  ", ""] {
        assert!(is_single_statement(sql), "{sql:?}");
    }
}

#[test]
fn is_single_statement_refuses_a_second_statement() {
    for sql in [
        "SELECT 1; DROP TABLE t",
        "SELECT 1; -- note",
        "SELECT 1;/* note */",
        "COMMIT; DELETE FROM t;",
    ] {
        assert!(!is_single_statement(sql), "{sql}");
    }
}

#[test]
fn is_single_statement_refuses_a_separator_it_cannot_place() {
    // Inside a string, a comment or an executable comment the `;` separates
    // nothing, or does: telling which depends on the server's sql_mode.
    for sql in [
        "SELECT 'a;b'",
        "SELECT 1 /* ; */",
        "SELECT 1 /*!50000 ; DROP TABLE t */",
        "SELECT `a;b` FROM t",
    ] {
        assert!(!is_single_statement(sql), "{sql}");
    }
}

#[test]
fn may_switch_database_reads_the_first_keyword() {
    for sql in [
        "USE shop",
        "  use `shop`;",
        "Use`shop`",
        "-- switch\nUSE shop",
        "# switch\nUSE shop",
        "/* switch */ USE shop",
    ] {
        assert!(may_switch_database(sql), "{sql}");
    }
    for sql in [
        "SELECT * FROM t USE INDEX (i)",
        "USER",
        "UPDATE users SET a = 1",
        "-- USE shop",
        "",
    ] {
        assert!(!may_switch_database(sql), "{sql}");
    }
}

#[test]
fn may_switch_database_finds_a_use_further_in() {
    for sql in [
        "BEGIN; USE b; COMMIT",
        "SELECT 1;use`b`",
        "/*!50001 USE b */",
        "/*!50001USE b*/",
        "/*M!100100 USE b */",
        "SELECT 1 /*! ; USE b */",
        // Not a statement, but only the server's sql_mode could tell.
        "SELECT 'a; USE b'",
    ] {
        assert!(may_switch_database(sql), "{sql}");
    }
    for sql in [
        "SELECT * FROM t USE INDEX (i);",
        "SELECT 'how to use it'",
        "BEGIN; UPDATE users SET a = 1; COMMIT",
        "SELECT /*!40001 SQL_NO_CACHE */ * FROM t",
    ] {
        assert!(!may_switch_database(sql), "{sql}");
    }
}
