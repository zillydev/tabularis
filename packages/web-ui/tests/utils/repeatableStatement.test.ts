import {describe, expect, it} from 'vitest';
import {isRepeatable} from '@/utils/repeatableStatement';
import {resolveSqlSyntax} from '@/utils/sqlSyntax';

const writes: [string | undefined, string][] = [
    ['postgres', 'UPDATE t SET a = 1 WHERE id = 2'],
    ['postgres', 'DELETE FROM users RETURNING *'],
    ['postgres', 'SET search_path TO app'],
    ['postgres', 'SELECT 1; DELETE FROM t; SELECT 2'],
    ['postgres', '-- note\nDELETE FROM users'],
    ['mysql', '# note\nDELETE FROM users'],
    ['postgres', "SELECT '--'; DELETE FROM users"],
    ['mysql', "SELECT 'it\\'s -- '; DELETE FROM users"],
    ['postgres', "SELECT '\\' AS sep;\nDELETE FROM t -- it's all"],
    ['postgres', 'SELECT $$ -- $$; DELETE FROM users'],
    ['postgres', "SELECT $$'$$; DELETE FROM t WHERE id < 9; SELECT $$'$$"],
    ['postgres', 'WITH gone AS (DELETE FROM users RETURNING *) SELECT * FROM gone'],
    ['postgres', 'WITH gone AS (SELECT id FROM t) DELETE FROM t'],
    [
        'postgres',
        "WITH ids AS (SELECT id FROM t WHERE a LIKE '1\\%' ESCAPE '\\'), del AS (DELETE FROM t WHERE k = 'x' RETURNING *) SELECT * FROM del",
    ],
    [
        'postgres',
        'WITH d AS (WITH y AS (SELECT 1) DELETE FROM t USING y RETURNING *) SELECT * FROM d',
    ],
    ['postgres', 'WITH d AS (UPDATE t SET a = 1 RETURNING *) SELECT * FROM d'],
    ['mssql', 'WITH a AS (SELECT 1 AS id) DELETE t FROM t JOIN a ON a.id = t.id'],
    ['postgres', 'SELECT * INTO backup FROM users'],
    ['postgres', "SELECT nextval('s')"],
    ['oracle', 'SELECT s.NEXTVAL FROM dual'],
    ['mssql', 'SELECT NEXT VALUE FOR seq'],
    ['postgres', 'EXPLAIN ANALYZE DELETE FROM users'],
    ['postgres', 'EXPLAIN (ANALYZE, BUFFERS) UPDATE t SET a = 1'],
    ['postgres', 'EXPLAIN ("analyze") DELETE FROM t'],
    ['mysql', 'EXPLAIN ANALYZE FORMAT=TREE DELETE t FROM t'],
    ['mysql', 'DESC ANALYZE DELETE t FROM t'],
    ['mysql', '/*!50000 DELETE FROM t */'],
    ['mysql', "SELECT 1 /*! INTO OUTFILE 'x' */"],
    ['mysql', "SELECT 1; /*!99999 ' */ DELETE FROM t -- '"],
    ['mssql', 'WITH dup AS (SELECT 1 AS id) DELETE [dup]'],
    ['mssql', 'SELECT 1 AS a DROP TABLE t'],
    ['mssql', 'SELECT 1 EXEC purge'],
    ['mssql', 'SELECT 1\nGO\npurge_users'],
    ['oracle', 'SELECT 1 FROM dual\n/\nBEGIN purge_users; END;'],
    ['sqlite', 'PRAGMA user_version = 5'],
    ['sqlite', 'PRAGMA optimize'],
    ['mysql', 'CALL cleanup()'],
    ['postgres', 'SELECT 1 -- x\rDELETE FROM t'],
    ['postgres', "SELECT '\u2019; DELETE FROM t; --'"],
    ['generic', 'SELECT 1 DROP TABLE t'],
    [undefined, 'DEL key'],
    [undefined, 'DROP TABLE users'],
    [undefined, 'SELECT 1; DELETE FROM users'],
    [undefined, 'MATCH (n) DETACH DELETE n RETURN n'],
    [undefined, 'db.users.deleteMany({})'],
    [undefined, 'db.users.findOneAndUpdate({}, {})'],
    [undefined, 'db.users.findOneAndDelete({})'],
    [undefined, "db.users.aggregate([{ $out: 'copy' }])"],
    [undefined, 'db.users.aggregate([{ "$merge": \'copy\' }])'],
];

const reads: [string | undefined, string][] = [
    ['postgres', 'SELECT * FROM users'],
    [undefined, 'SELECT * FROM users;'],
    ['postgres', 'SELECT 1; SELECT 2;'],
    ['mysql', 'SHOW CREATE TABLE users'],
    ['sqlite', 'PRAGMA table_info(users)'],
    ['postgres', "SELECT 'x; DELETE FROM users'"],
    ['mysql', "SELECT 'it\\'s; DELETE FROM t'"],
    ['postgres', 'SELECT * FROM users -- delete from users'],
    [undefined, "SELECT 'DROP TABLE' AS threat"],
    ['postgres', 'SELECT * FROM users FOR UPDATE'],
    ['postgres', 'SELECT * FROM users WHERE (delete = false) AND (update > now())'],
    ['mysql', "SELECT CONCAT(INSERT('abc', 1, 1, 'x'), REPLACE('a', 'a', 'b'))"],
    ['postgres', 'SELECT update_count, deleted FROM users'],
    ['postgres', "WITH a AS (SELECT 1) SELECT REPLACE(name, 'a', 'b') FROM a"],
    ['mysql', 'SELECT /*!40001 SQL_NO_CACHE */ * FROM users'],
    ['mysql', "SELECT '/*!' FROM users"],
    ['postgres', 'EXPLAIN DELETE FROM users'],
    ['postgres', "EXPLAIN ANALYZE SELECT replace(name, 'a', 'b') FROM users"],
    ['postgres', 'EXPLAIN (ANALYZE, BUFFERS) (SELECT * FROM users)'],
    ['mssql', "SELECT id, REPLACE(name, '-', '') AS n FROM users"],
    ['mssql', 'SELECT id, copy, load, refresh FROM users'],
    ['mssql', 'SELECT * FROM a INNER MERGE JOIN b ON a.id = b.id'],
    ['mssql', 'SELECT [insert], "delete" FROM t'],
    [undefined, 'SELECT commit, author, begin FROM git_log WHERE set = 1'],
    ['generic', "SELECT * FROM users WHERE a = 'x; drop table y'"],
];

/** What the editor passes: the resolved syntax of the connection's driver. */
const syntaxOf = (dialect: string | undefined) =>
    resolveSqlSyntax({sql_dialect: dialect} as Parameters<typeof resolveSqlSyntax>[0]);

describe('isRepeatable', () => {
    it.each(writes)('refuses a write even when it was paged (%s): %s', (dialect, sql) => {
        expect(isRepeatable(sql, dialect, true)).toBe(false);
        expect(isRepeatable(sql, syntaxOf(dialect), true)).toBe(false);
    });

    it.each(reads)('repeats a read (%s): %s', (dialect, sql) => {
        expect(isRepeatable(sql, dialect, false)).toBe(true);
        expect(isRepeatable(sql, syntaxOf(dialect), false)).toBe(true);
    });

    it.each([
        'db.users.find({}).sort({ createdAt: -1 })',
        'db.settings.find({})',
        "db.logs.find({ msg: 'drop' })",
    ])('repeats another language only when its driver paged it: %s', (query) => {
        expect(isRepeatable(query, undefined, true)).toBe(true);
        expect(isRepeatable(query, undefined, false)).toBe(false);
    });
});
