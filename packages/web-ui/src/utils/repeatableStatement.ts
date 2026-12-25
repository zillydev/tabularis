import {scanNonCodeSpans, type Dialect, type DialectInput} from './sqlSplitter';
import {leadingKeyword} from './sqlSplitter/classify';

const DIALECTS: readonly Dialect[] = ['postgres', 'mysql', 'mssql', 'sqlite', 'oracle', 'generic'];

const EXPLAIN_KEYWORDS = new Set(['EXPLAIN', 'DESCRIBE', 'DESC']);

const READ_KEYWORDS = new Set([
    ...EXPLAIN_KEYWORDS,
    'SELECT',
    'WITH',
    'SHOW',
    'PRAGMA',
    'TABLE',
    'VALUES',
]);

// The patterns below run on normalized statements: single spaces, no comments,
// and `""` for every string and quoted name.
const EXPLAIN_PREFIX =
    /^.*?\b(?:explain|describe|desc)\b(?: ?\((?![ (]*(?:select|with|values|table)\b)[^)]*\)| (?:analy[sz]e|verbose|extended|partitions|query plan|plan for|format ?= ?(?:\w+|""))(?!\w))*/i;

// ANALYZE runs the statement it explains, and SQLite applies some pragmas while
// planning. A quoted option could be either.
const EXPLAIN_RUNS = /\banaly[sz]e\b|\bpragma\b|\bexplain ?\([^)]*""/i;

// PRAGMA name(value) sets most pragmas, so only the listed ones read with an argument.
const READ_PRAGMA =
    /\bpragma (?:(?:\w+|"") ?\. ?)?(?:(?:(?:table|index)_x?info|(?:table|index|foreign_key)_list|(?:foreign_key|integrity|quick)_check) ?\(|(?!optimize\b|incremental_vacuum\b|\w*checkpoint\b|shrink_memory\b)\w+ ?$)/i;

// A read can still write: SELECT ... INTO, sequences, and CTEs whose body or
// final statement changes rows.
const WRITE_INSIDE_READ =
    /\binto\b|\b(?:next|set)val ?\(|\. ?nextval\b|\bnext value for\b|\bdelete from\b|[()] ?(?:insert|update|delete|merge|replace) (?!is\b|in\b|and\b|or\b|not\b|like\b|join\b|union\b)[^ (=<>!]|\b(?:create|alter|drop|truncate) (?:or \w+ )?(?:table|view|index|database|schema|proc|procedure|function|trigger|user|role|login|sequence)\b/i;

// T-SQL runs statements in a row without a separator. These words are reserved
// there, so they never name a column. JavaScriptCore needs `\b` before the lookbehind.
const TSQL_WRITE_WORDS =
    '\\b(?<!\\bfor |@)(?:insert|update|delete|drop|create|alter|exec|execute|set|declare|begin|commit|rollback|grant|revoke|deny|kill|shutdown|dbcc|reconfigure|backup|restore|writetext|updatetext|checkpoint|revert|truncate table|merge(?! (?:join|union))|use(?! (?:hint|plan))|(?:enable|disable) trigger|(?:send on|end) conversation|receive(?= (?!from\\b|as\\b)[\\w*"]))(?!\\w)';
const TSQL_WRITE = new RegExp(TSQL_WRITE_WORDS, 'i');
// Without a declared dialect the same words may well be column names.
const POSSIBLE_TSQL_WRITE = new RegExp(
    `${TSQL_WRITE_WORDS}(?! ?(?:[,.:)=<>\`]|$|(?:from|as|is|in|between|like|and|or|asc|desc|where)\\b))`,
    'i',
);

// Commands and method calls that change data in languages other than SQL.
const NON_SQL_WRITE =
    /\b(?:insert|update|delete|replace|merge|remove|drop|truncate|create|alter|set|del|flushall|flushdb|call|exec|execute|copy|load|refresh|grant|revoke|kill)\b|\b\w*(?:insert|update|delete|replace|remove|drop|create|rename|write|modify)\w* ?\(|\$(?:out|merge)\b/i;

interface Reading {
    dialect: string | undefined;
    statements: string[];
}

const nameOf = (dialect: DialectInput | undefined): string | undefined =>
    typeof dialect === 'object' ? dialect.dialect : dialect;

function isKnownDialect(dialect: DialectInput | undefined): dialect is DialectInput {
    if (typeof dialect === 'object' && dialect.declared) return true;
    const name = nameOf(dialect);
    return name !== undefined && name !== 'generic';
}

function maskQuotesAndComments(sql: string, dialect: DialectInput): string {
    let masked = '';
    let cursor = 0;
    for (const {start, end} of scanNonCodeSpans(sql, dialect)) {
        const isComment = /^(?:--|\/\*|#)/.test(sql.slice(start, start + 2));
        masked += sql.slice(cursor, start) + (isComment ? ' ' : ' "" ');
        cursor = end;
    }
    return masked + sql.slice(cursor);
}

function splitMasked(masked: string, dialect: string | undefined): string[] {
    const separator =
        dialect === 'mssql'
            ? /;|^[ \t]*go(?:[ \t]+\d+)?[ \t]*$/im
            : dialect === 'oracle'
              ? /;|^[ \t]*\/[ \t]*$/m
              : ';';
    return masked
        .split(separator)
        .map((statement) => statement.replace(/\s+/g, ' '))
        .filter((statement) => statement.trim());
}

/**
 * Every way a server could read `sql`, as normalized statements: under each
 * dialect's quoting rules when the driver does not name its own.
 */
function possibleReadings(sql: string, dialect: DialectInput | undefined): Reading[] {
    // The backend straightens curly quotes before it runs a query, and PostgreSQL
    // also ends a line comment at a lone carriage return.
    const sent = sql.replace(/[\u2018\u2019]/g, "'").replace(/[\u201C\u201D]/g, '"');
    const texts = new Set([sql, sent, sent.replace(/\r(?!\n)/g, '\n')]);
    const dialects: readonly DialectInput[] = isKnownDialect(dialect) ? [dialect] : DIALECTS;
    return dialects.flatMap((d) =>
        [...texts].flatMap((text): Reading[] => {
            const name = nameOf(d);
            const masked = maskQuotesAndComments(text, d);
            if (name !== 'mysql' || !/\/\*M?!/.test(masked)) {
                return [{dialect: name, statements: splitMasked(masked, name)}];
            }
            // The server version decides whether `/*! ... */` runs or is skipped.
            const end = masked.lastIndexOf('*/') + 2;
            const skipped =
                masked.slice(0, end).replace(/\/\*M?![\s\S]*?\*\//g, ' ') + masked.slice(end);
            const run = masked.replace(/\/\*M?!\d*|\*\//g, ' ');
            // A `*/` inside a string does not end a comment that runs.
            const unwrapped = maskQuotesAndComments(text.replace(/\/\*M?!\d*/g, ' '), d);
            return [run, skipped, unwrapped].map((variant) => ({
                dialect: name,
                statements: splitMasked(variant, name),
            }));
        }),
    );
}

function updatesRows(statement: string): boolean {
    const start = statement.search(/\bupdate\b/i);
    return start !== -1 && /\bset\b/i.test(statement.slice(start));
}

function isRead(statement: string, tsqlWrite: RegExp | null): boolean {
    const keyword = leadingKeyword(statement);
    if (!READ_KEYWORDS.has(keyword)) return false;
    if (keyword === 'SHOW') return true;
    if (tsqlWrite?.test(statement)) return false;
    if (EXPLAIN_KEYWORDS.has(keyword)) {
        return (
            !EXPLAIN_RUNS.test(statement) ||
            isRead(statement.replace(EXPLAIN_PREFIX, ''), tsqlWrite)
        );
    }
    if (keyword === 'PRAGMA') return READ_PRAGMA.test(statement);
    return !WRITE_INSIDE_READ.test(statement) && !updatesRows(statement);
}

/** A function's own writes are not visible: `SELECT purge_users()` is a read. */
function isCertainlyRead(sql: string, dialect: DialectInput | undefined): boolean {
    const tsqlWrite = isKnownDialect(dialect) ? TSQL_WRITE : POSSIBLE_TSQL_WRITE;
    return possibleReadings(sql, dialect).every((reading) =>
        reading.statements.every((s) => isRead(s, reading.dialect === 'mssql' ? tsqlWrite : null)),
    );
}

/**
 * True when `sql` can be sent again without the user asking for it. A language
 * other than SQL counts as a read only if its driver paged the result.
 */
export function isRepeatable(
    sql: string,
    dialect: DialectInput | undefined,
    isPaged: boolean,
): boolean {
    if (isCertainlyRead(sql, dialect)) return true;
    if (isKnownDialect(dialect) || !isPaged) return false;
    if (/["']\$(?:out|merge)["']/.test(sql)) return false;
    return possibleReadings(sql, dialect).every(({statements}) =>
        statements.every((s) => !READ_KEYWORDS.has(leadingKeyword(s)) && !NON_SQL_WRITE.test(s)),
    );
}
