# Command line guide

`protium` converts files to `.protium` and back, runs SQL on them, and shows what is in them.

| Command | What it does |
|---|---|
| [`convert`](#convert) | Converts CSV, JSON, Parquet and Avro to `.protium` and back, and BER and DER to `.protium` |
| [`infer-schema`](#infer-schema) | Writes the schema that a file gets by default, as JSON |
| [`optimize-schema`](#optimize-schema) | Writes one schema for many files, with encodings chosen by measuring |
| [`sql`](#sql) | Runs an SQL query on one or more files |
| [`stats`](#stats) | Shows the size, the smallest and the largest value of every column |
| [`verify`](#verify) | Reads a whole file and checks it |
| [`slice`](#slice) | Copies some columns into a new file |
| [`compare`](#compare) | Compares zstd, lz4 and snappy on your data |
| [`catalog`](#catalog) | Lists and checks schemas that are kept outside of the files |

`protium <command> --help` describes all options. Results go to standard output, messages to
standard error. The exit status is 0 if the command worked, and 1 or 2 after an error.

Three words that this guide needs:

- A **stripe** is a block of rows, 131,072 by default. SQL can skip whole stripes.
- An **encoding** is the way in which the values of a column are stored. Every type has a default.
- A **schema** is the list of the columns, with a type and the encodings for each. Every file has
  its schema inside.

The tests of the project run the examples of this guide, so they show what the program prints.

## Install

<!-- For the first release with archives: delete this line, and the arrow below.

Every [release](https://github.com/protium-data/protium/releases) has the program for these systems:

| System | Archive |
|---|---|
| Linux on x86-64 | `protium-x86_64-unknown-linux-gnu.tar.gz` |
| Linux on ARM | `protium-aarch64-unknown-linux-gnu.tar.gz` |
| macOS on Apple's CPUs | `protium-aarch64-apple-darwin.tar.gz` |
| macOS on Intel's CPUs | `protium-x86_64-apple-darwin.tar.gz` |

```bash
archive=protium-x86_64-unknown-linux-gnu.tar.gz
curl -LO https://github.com/protium-data/protium/releases/latest/download/$archive
tar -xzf $archive
mv ${archive%.tar.gz}/protium ~/.local/bin/     # or to another folder of your PATH
```

The programs for x86-64 run on every CPU. Your own [build for AVX2](#faster-builds-for-x86-64) can be
a little faster. Linux needs glibc 2.28 from 2018 or later, which Debian 10, Ubuntu 20.04 and RHEL 8
have, but not Alpine. macOS must be 11 or later. It stops the program if a browser has downloaded
it, because it is not registered with Apple: `xattr -d com.apple.quarantine protium` allows it.

You can check a download with its checksum, and that GitHub has built it from this repository:

```bash
curl -LO https://github.com/protium-data/protium/releases/latest/download/$archive.sha256
sha256sum -c $archive.sha256                    # on macOS: shasum -a 256 -c
gh attestation verify $archive -R protium-data/protium
```

If you have [cargo-binstall](https://github.com/cargo-bins/cargo-binstall), `cargo binstall protium`
does the same as the first four commands.

### From the source code

-->
```bash
cargo install protium --locked --features cli,datafusion
```

This builds the program from its source code. It needs [Rust](https://rustup.rs) 1.95 or later, and
takes a few minutes. Without `datafusion` there is no `protium sql`, the program is much smaller,
and Rust 1.88 is enough. In a clone of the repository, write `--path .` instead of `protium`.

### Faster builds for x86-64

By default, Rust compiles for every x86-64 CPU, so the program cannot use newer instructions. If all
your CPUs have AVX2, like most since 2015, turn them on. Queries then take up to 15 % less time, and
the files stay the same. A program that is built like this stops with "illegal instruction" on a CPU
without AVX2.

```bash
RUSTFLAGS="-C target-feature=+avx2,+bmi1,+bmi2,+lzcnt" \
    cargo install protium --locked --features cli,datafusion
```

ARM CPUs, such as Apple's, need no options. For your own programs see the
[library guide](LIBRARY.md#faster-builds-for-x86-64).

## convert

```console
$ cat events.csv
ts,user_id,event_type,amount
2026-01-01T08:00:00Z,17,view,
2026-01-01T08:00:02Z,42,buy,19.90
2026-01-01T08:00:05Z,17,buy,5.25
2026-01-02T09:30:00Z,8,view,
2026-01-02T09:31:10Z,42,buy,7.00
2026-01-03T07:15:00Z,17,share,
$ protium convert events.csv -o events.protium
wrote 'events.protium'
$ protium convert events.protium -o events.parquet
wrote 'events.parquet'
```

One of the two files must be a `.protium` file, and only one: to give such a file other encodings or
stripes, convert it to Parquet and back. The extensions say which formats the files have:

| Format | Extensions | Name for `--from`, `--to` | Input | Output |
|---|---|---|---|---|
| CSV | `.csv` | `csv` | yes | yes |
| JSON | `.json`, `.ndjson` | `json`, `ndjson` | one object per line, or one array of objects | one object per line |
| Parquet | `.parquet` | `parquet` | yes | yes |
| Avro | `.avro` | `avro` | yes | yes |
| BER, DER | `.ber`, `.der` | `ber`, `der` | [with ASN.1 modules](#records-in-ber-and-der) | no |

- `--from csv` reads a file with another extension as CSV, for example `.txt`. `--to` does the
  same for the output.
- Unpack compressed files such as `.csv.gz` first. Parquet files can use snappy, lz4 or zstd
  inside, but not gzip or Brotli. Avro files can use deflate.
- An older file with the name of the output is replaced, but only when the conversion worked.
- `convert` reads one input. To put CSV files with the same columns into one:
  `awk 'FNR > 1 || NR == 1' day*.csv > all.csv`.
- `/dev/stdout` works as the output, with `--to`. From a pipe, read CSV or JSON with `--schema`, or
  BER: `… | protium convert /dev/stdin --from csv --schema day.schema.json -o day.protium`. Other
  inputs must be files, because they are read more than once.

### CSV

The first line must have the names of the columns, and the text must be UTF-8. A row with more
fields than the first line is an error. Fields that are missing at the end of a row are empty, and
blank lines are not rows. All rows are read to find the types:

| Values of the column | Type |
|---|---|
| whole numbers | `I64` |
| fractions, or both | `F64` |
| UUIDs in lower case, with hyphens | `Uuid` |
| anything else, also dates, times and `true` | `Utf8`, which is text |
| one of these, and empty fields, `NULL`, `null` or `NA` | `Nullable<…>` |

- Numbers that would change stay text, for example `007`, `+49`, whole numbers from 2^63 on, and
  `1e400`.
- Fractions with up to 15 digits are exact, and come back in the shortest form: `1.10` as `1.1`.
  More digits are rounded, without a warning. A decimal
  [in a schema](#dates-and-decimals-from-csv-and-json) keeps all of them.
- Dates and times stay text, exactly as they were. Most of them still need little space: if all
  texts of a column have a date and a time in the same form, with the year first and with seconds,
  such as `2026-01-31 17:50:52`, they are stored as numbers. Others, such as `31.01.2026 17:50:52`,
  are compressed like any text and need about six times as much. If you want real dates, say so in a
  schema too.
- `--delimiter ';'` sets another separator for the input or the output. For a tab, write
  `--delimiter $'\t'`. With the wrong separator, every row becomes a single text, usually without an
  error.

### Texts that mean null

Some files have a `-` or `-999` where there is no value. A single `-` makes a column of numbers
text. With `--null-value` it is null, and the column stays numbers:

```console
$ cat signal.csv
time,rsrp
1,-90
2,-
3,-999
$ protium convert signal.csv -o signal.protium --null-value - --null-value -999
wrote 'signal.protium'
$ protium convert signal.protium -o back.csv && cat back.csv
wrote 'back.csv'
time,rsrp
1,-90
2,
3,
```

The option can be given several times. It replaces the default, which is `NULL`, `null` and `NA`.
The field must have exactly this text: `-999` does not stand for `-999.0`. The empty text always
means null. `infer-schema` and `optimize-schema` have the option too, and write the texts into the
schema, so `convert --schema` does not need it.

### JSON

A JSON file has one object per line, or one array with all objects. All of them are read to find the
columns and their types. A field that some objects do not have is null there.

| Values of the field | Type |
|---|---|
| whole numbers | `I64`. With some above 9223372036854775807 `U64`, or text if others are negative |
| fractions, or both | `F64` |
| `true` and `false` | `Bool` |
| UUIDs in lower case, with hyphens | `Uuid` |
| other texts, also dates and times | `Utf8`, which is text |
| objects | `Struct`, with a type for every field. A `Map` if all of them are `{}` |
| arrays | `List` |
| several of these | `Union` |
| one of these, and `null` or nothing | `Nullable<…>` |

- Fractions with up to 15 digits are exact. More digits are rounded, without a warning. A decimal
  [in a schema](#dates-and-decimals-from-csv-and-json) keeps all of them. Whole numbers that are too
  large for 64 bits are text.
- An object that has the same name twice is an error.

### Nested data

JSON, Parquet and Avro can have columns with several values in a row, up to 64 levels deep. CSV has
no such types. There, a struct becomes a column per field, and everything else JSON text:

```console
$ cat cells.json
{"cell":1,"position":{"lat":51.5,"lon":7.4},"tags":["indoor","5g"]}
{"cell":2,"position":{"lat":51.6,"lon":7.5},"tags":[]}
$ protium convert cells.json -o cells.protium
wrote 'cells.protium'
$ protium convert cells.protium -o cells.csv && cat cells.csv
wrote 'cells.csv'
cell,position.lat,position.lon,tags
1,51.5,7.4,"[""indoor"",""5g""]"
2,51.6,7.5,[]
```

Reading this CSV file again does not give the nested data back. With `--csv-strict`, a list, map or
union is an error instead.

### What other formats get

Whole numbers, fractions, texts, `true` and `false` are the same everywhere. The others:

| Type | CSV | JSON | Parquet | Avro |
|---|---|---|---|---|
| null | empty | `null` | null | null |
| `Date` | `2026-01-31` | the same, as text | date | `date` |
| `Datetime` | `2026-01-31T12:00:00.250`, with a `Z` at the end if it has a time zone | the same, as text | timestamp; seconds become milliseconds | `timestamp-*` with a time zone, `local-timestamp-*` without one; seconds become milliseconds |
| `Time` | `12:30:00` | the same, as text | time | `time-millis`, `time-micros`; for nanoseconds `long` |
| `Duration` | `36:00:00` | the same, as text | int64 without a unit | `long` without a unit |
| `Decimal` | `1.10` | the same, as text | decimal | `decimal` |
| `Uuid` | text | text | UUID | `uuid` |
| `Binary` | hexadecimal digits | hexadecimal digits | bytes | `bytes` |
| NaN, infinity | `NaN`, `inf`; in JSON text `null` | `null`, with a warning | the same | the same |
| `Struct` | a column per field | object | group | `record` |
| `List`, `Map` | JSON text | array, object | list, map | `array`, `map` (keys must be text) |
| `Union` | JSON text such as `{"int":1}` | object such as `{"int":1}` | a struct with a field per kind, one of them set | union |

- In CSV, null and the empty text look the same.
- `Binary` comes back from CSV and JSON with a [schema](#schemas). Without one, the digits are text.
- Read back from JSON or Parquet, a `Union` is a struct with a field per kind. From JSON, a `Map` is
  a struct too, unless a [schema](#schemas) says that it is a map, or all of its rows are empty.
- Avro has no names with other characters than letters, digits and `_`, or with a digit at the
  start. It also has no whole numbers above 9223372036854775807, no `Map` with the same key twice,
  and no `Union` with the same type twice. These are an error; use Parquet for such data.
- An export holds the whole table in memory. Parquet files are written without compression.

### Smaller files

The default encodings are fixed for every type and fast to write. `--optimize` measures several
encodings for every column on the first rows, and takes the smallest. Sizes in MB, with the time of
the conversion on a Linux server with an AMD EPYC 7642:

| Table | Input | Default | `--optimize` |
|---|---:|---:|---:|
| Web analytics, 1,000,000 rows, 105 columns | Parquet, 175.0 | 97.2 (2.8 s) | 81.1 (11.3 s) |
| 5G measurements, 498,020 rows, 34 columns | CSV, 100.4 | 8.6 (2.3 s) | 8.3 (2.9 s) |
| 5G scanner, 1,602,718 rows, 18 columns | CSV, 193.3 | 9.9 (3.6 s) | 6.6 (4.0 s) |

The scanner table got smaller because of **columns that repeat together**, such as the frequency,
the channel and the ID of a cell. Every combination of their values is stored once per stripe, with
a number per row. `--optimize` finds such columns by itself, and `--group` names them by hand:

```bash
protium convert scan.csv -o scan.protium --group frequency,channel,cell_id
```

Use `--group` several times for several groups. A group is used only in stripes where it saves
space; `protium stats` shows in how many. Reading one of the columns alone gets slower.

To convert many files of the same kind, choose the encodings once with
[`optimize-schema`](#optimize-schema).

### Stripes, memory and Bloom filters

`--stripe-rows` sets the number of rows per stripe, 131,072 by default. `--stripe-rows 0` puts all
rows into one. Smaller stripes need less memory for writing, and SQL can skip more, but the file
gets larger. The web analytics table with 10,000 rows per stripe needs 200 instead of 988 MB of
memory on the same server, and the file has 101.6 instead of 97.2 MB. With fewer rows it grows
faster: 5G tables got 17 % larger with 1,000 rows per stripe, and 83 % with 100 (medians of 11
tables).

A JSON file with one large array is read as a whole, so one object per line needs less memory.

**Bloom filters** help to find single values in columns with many different ones, such as
subscriber IDs. SQL can then skip the stripes without the value:

```bash
protium convert records.csv -o records.protium --bloom imsi,cell_id
```

They cost about 1.2 bytes per different value and stripe. Columns with few different values do not
need one, because [these are stored anyway](#why-queries-are-fast). There are no Bloom filters for
booleans, decimals and nested data.

### All options

| Option | Used for | What it does |
|---|---|---|
| `-o`, `--output FILE` | everything | The output file |
| `--from FORMAT`, `--to FORMAT` | everything | The formats, if the extensions do not say them |
| `--schema FILE` | writing `.protium` | [A schema](#convert-with-a-schema) for the types and encodings |
| `--strict-schema` | writing `.protium` | Data that does not fit the schema is an error |
| `--optimize` | writing `.protium` | [Chooses the encodings by measuring](#smaller-files). Not together with `--schema` |
| `--group A,B` | writing `.protium` | [Columns that repeat together](#smaller-files). Replaces the groups of `--optimize` or `--schema` |
| `--bloom A,B` | writing `.protium` | [Bloom filters](#stripes-memory-and-bloom-filters) |
| `--stripe-rows N` | writing `.protium` | [Rows per stripe](#stripes-memory-and-bloom-filters) |
| `--catalog DIR` | everything | [Keeps the schema in a directory](#catalog) |
| `--delimiter CHAR` | CSV | The separator, by default `,` |
| `--null-value TEXT` | reading CSV | [A text that means null](#texts-that-mean-null) |
| `--csv-strict` | writing CSV | [A list, map or union](#nested-data) is an error |
| `--asn1 PATH`, `--type NAME`, `--split`, `--skip-unknown`, `--raw TYPES` | reading BER, DER | [Records in BER and DER](#records-in-ber-and-der) |

Do not put spaces after the commas of lists, such as `--bloom imsi,cell_id`.

## Schemas

A schema says which type and which encodings every column has. `convert` finds one for every file
by itself. Keep one in a file if you have many files of the same kind, if you need types that CSV
does not have, or if wrong data must not get through.

### infer-schema

Writes the schema that `convert` would use, as JSON:

```console
$ cat day1.csv
time,cell,rsrp
1,101,-95
2,102,-101
$ protium infer-schema day1.csv --out day1.schema.json
schema written to 'day1.schema.json'
```

| Option | What it does |
|---|---|
| `--out FILE` | Writes to a file instead of standard output |
| `--delimiter CHAR`, `--null-value TEXT` | As for `convert` |
| `--type NAME`, `--import PATH` | For [ASN.1 modules](#records-in-ber-and-der): the type of the records, and more modules |

It reads CSV, JSON, Parquet and Avro files, and also files without data: Avro schemas (`.avsc`) and
ASN.1 modules (`.asn`, `.asn1`). The extension must be right.

### optimize-schema

Writes a schema with encodings that were chosen by measuring, and with the
[columns that repeat together](#smaller-files). With several files, the types fit all rows of all
files, and notes say which file made a type wider:

```console
$ cat day2.csv
time,cell,rsrp
3,101,-95.5
$ cat day3.csv
time,cell,rsrp,note
4,x19,-99,moved
$ protium optimize-schema day1.csv day2.csv day3.csv --out cells.schema.json
note: 'rsrp' is stored as F64 instead of I64, because of 'day2.csv'
note: 'cell' is stored as Utf8 instead of I64, because of 'day3.csv'
note: 'note' is stored as Nullable<Utf8>, because not all files have it
optimized schema written to 'cells.schema.json'
$ for day in day1 day2 day3; do protium convert $day.csv -o $day.protium --schema cells.schema.json; done
wrote 'day1.protium'
wrote 'day2.protium'
wrote 'day3.protium'
```

This is the best way to convert many files of one kind: the encodings are measured once, the types
are the same in all files, and the files are about as small as with `--optimize`. `day*.csv` works
too, of course.

| Option | What it does |
|---|---|
| `--out FILE` | Writes to a file instead of standard output |
| `--sample-rows N` | Rows to measure, in all files together. Default 131,072; 0 means all. The types always fit all rows |
| `--zstd-level LEVEL` | Level 1 to 22 where zstd is used. By default 3, or 7 where that saves more than 3 % |
| `--delimiter CHAR`, `--null-value TEXT` | As for `convert` |

The input can be CSV, JSON, Parquet or Avro files, all of the same format. The extensions must be
right.

### Convert with a schema

If a value does not fit its type, the column gets a type that all values fit, and a warning says so.
With `--strict-schema`, the schema is a contract: such data is an error, and no file is written.

```console
$ protium convert day3.csv -o day3.protium --schema day1.schema.json
warning: 'cell' is stored as Utf8 instead of I64: row 1 has "x19"
warning: left out, because the schema does not have them: note
wrote 'day3.protium'
$ protium convert day3.csv -o day3.protium --schema day1.schema.json --strict-schema
error: loading data from 'day3.csv': column 'cell' does not fit its type I64: row 1 has "x19"
```

| In the input | With `--schema` | Also with `--strict-schema` |
|---|---|---|
| a value that does not fit the type | wider type, and a warning | error with the column and row |
| null in a column that is not nullable | nullable, and a warning | error |
| a column that the schema does not have | left out, with a warning | error |
| a column of the schema is missing | null in all rows; a warning if it was not nullable | error if it is not nullable |
| another order of the columns | the order of the schema | the same |

In a text column that is not nullable, `NULL` and empty fields stay text. Data that fits costs no
extra time. If something does not fit, the input is read again to find the new types, so the
conversion takes longer. From a pipe, which can be read only once, and in
[BER records](#records-in-ber-and-der), whose modules say the types, it is always an error. The
schema file itself is never changed.

### Dates and decimals from CSV and JSON

CSV and JSON have no types for dates and exact decimals, so name them in a schema. Change one from
`infer-schema`, or write it by hand:

```console
$ cat prices.csv
day,at,price
2026-01-01,2026-01-01T12:00:00Z,1.10
2026-01-02,2026-01-02T12:00:00Z,2.50
$ cat prices.schema.json
{"version": 1, "columns": [
  {"name": "day", "logical_type": {"kind": "date", "unit": "days"}, "encodings": [[{"id": "pcodec"}]]},
  {"name": "at", "logical_type": {"kind": "datetime", "unit": "seconds", "timezone": "UTC"}, "encodings": [[{"id": "pcodec"}]]},
  {"name": "price", "logical_type": {"kind": "decimal128", "precision": 9, "scale": 2}, "encodings": [[{"id": "pcodec"}], [{"id": "pcodec"}]]}]}
$ protium convert prices.csv -o prices.protium --schema prices.schema.json --strict-schema
wrote 'prices.protium'
$ protium sql "SELECT sum(price) AS total, max(day) AS last FROM prices" prices.protium
+-------+------------+
| total | last       |
+-------+------------+
| 3.60  | 2026-01-02 |
+-------+------------+
```

- Dates look like `2026-01-31`, times and durations like `12:30:00`, and dates with a time like
  `2026-01-31T12:00:00`, with a `T` in the middle and a `Z` at the end if you like. A column with a
  `timezone` takes them as UTC, and one without as local time. A fraction such as `12:30:00.250`
  needs the unit `millis`, `micros` or `nanos`. Other forms do not fit, for example a space instead
  of the `T`, or `+01:00` at the end. They stay text, which SQL can still use: `at::timestamp` reads
  the form with a space. Dates that do not exist, such as `2026-02-30`, do not fit either.
- A decimal can have as many digits as its `precision`, and as many after the point as its `scale`.
- The description of the format has [all types](FORMAT.md#types-and-their-leaves) as they are
  written here. `encodings` needs a list for every leaf in that table: one for a `date`, two for a
  `decimal128`. A column with empty fields is a `nullable`, with a list more in front:

  ```json
  {"name": "day", "logical_type": {"kind": "nullable", "inner": {"kind": "date", "unit": "days"}},
   "encodings": [[{"id": "bitpack_auto"}, {"id": "zstd"}], [{"id": "pcodec"}]]}
  ```
- An Avro schema works as well: `protium infer-schema prices.avsc --out prices.schema.json`.

## sql

```console
$ protium sql "SELECT event_type, count(*) AS n, sum(amount) AS total
>     FROM events GROUP BY event_type ORDER BY n DESC, event_type" events.protium
+------------+---+-------+
| event_type | n | total |
+------------+---+-------+
| buy        | 3 | 32.15 |
| view       | 2 |       |
| share      | 1 |       |
+------------+---+-------+
$ cat users.csv
user_id,name
8,Ann
17,Bob
42,Eve
$ protium convert users.csv -o users.protium
wrote 'users.protium'
$ protium sql "SELECT name, count(*) AS events
>     FROM events JOIN users USING (user_id) GROUP BY name ORDER BY name" events.protium users.protium
+------+--------+
| name | events |
+------+--------+
| Ann  | 1      |
| Bob  | 3      |
| Eve  | 2      |
+------+--------+
```

Every file is a table with the name of the file, without folder and extension. `name=path` gives it
another name: `protium sql "SELECT count(*) FROM jan" jan=2026-01.protium`.
`SELECT * FROM jan UNION ALL SELECT * FROM feb` puts files with the same columns together.

- Write the names of files and columns exactly as they are, with capital and small letters.
- Put a name in double quotes if it starts with a digit, has other characters than letters, digits
  and `_`, or is a word of SQL such as `interval`. Without them, `5g_rsrp` is the number 5 in every
  row.
  The shell must not remove them: `protium sql 'SELECT "5g_rsrp" FROM cells' cells.protium`.
- Without `ORDER BY`, the rows come in any order.
- `DESCRIBE events` lists the columns and their types.
- To calculate with times that are text, cast them: `max(ts::timestamp) - min(ts::timestamp)`.
  Functions such as `date_trunc('day', ts)` take the text as it is.
- Fields of a struct are `position['lat']`, the first element of a list is `tags[1]`, and
  `unnest(tags)` gives a row per element.
- Binary columns are shown as hexadecimal digits. Some Parquet files have their texts in such
  columns; `CAST(url AS VARCHAR)` shows them.
- Compare a UUID with `X'…'`, with its 32 digits between the quotes. A text is an error.
- `FROM events TABLESAMPLE (10 PERCENT)` takes about 10 % of the rows, and
  `TABLESAMPLE (100 ROWS)` takes 100 of them. Every row has the same chance.

The SQL comes from [Apache DataFusion](https://datafusion.apache.org/user-guide/sql/), version 56:
joins, subqueries, `WITH`, window functions and more than 200 functions. Its documentation can
describe a newer version. No query changes the rows of a table; only `COPY` writes a file.

### Write the result to a file

```console
$ protium sql "COPY (SELECT ts, amount FROM events WHERE amount > 6 ORDER BY ts) TO 'large.csv'" events.protium
+-------+
| count |
+-------+
| 2     |
+-------+
$ cat large.csv
ts,amount
2026-01-01T08:00:02Z,19.9
2026-01-02T09:31:10Z,7.0
```

The ending of the name says the format: `.csv`, `.json` or `.arrow`. An older file is replaced when
the new one is complete. Use this for large results, because a result on the screen is first
collected in memory. For a `.protium` file, write CSV and convert it. To get whole columns with their
types, use [`slice`](#slice).

### Why queries are fast

A query reads only the columns that it names, and leaves out what it does not need:

- `count(*)`, `min` and `max` of a whole table usually need no data at all.
- Every stripe has the smallest and the largest value of each column. If there are few different
  values, it has all of them: at most 256, at most one for every 16 rows, and up to 8 KB of text
  (not for booleans and decimals). Stripes that cannot match are skipped. This works best if the
  rows are sorted by the column, as times often are.
- For other columns with many values, [Bloom filters](#stripes-memory-and-bloom-filters) let `=` and
  `IN` skip stripes.
- In the other stripes, the columns in `WHERE` are read first. Of the rest, only the parts with rows
  that match are read, in pages of 16,384 rows.
- For `ORDER BY ts DESC LIMIT 10`, the stripes with the latest times are read first, and then only what
  can have later ones than the ten so far. `min` and `max` with a condition do the same. If several
  rows have the same `ts`, any of them can be in the result. Add a column to the order to always get
  the same ones.

`EXPLAIN` shows how many stripes a query reads:

```console
$ protium convert events.csv -o small.protium --stripe-rows 2
wrote 'small.protium'
$ protium sql "EXPLAIN SELECT user_id FROM small WHERE ts >= '2026-01-03'" small.protium | grep -o 'stripes=[0-9/]*'
stripes=1/3
```

| These conditions can skip stripes | These cannot |
|---|---|
| `=`, `<`, `<=`, `>`, `>=`, `BETWEEN`, `IN (…)` | `<>`, `NOT IN`, unless a stripe has no other values |
| `LIKE 'abc%'`, `starts_with(name, 'abc')` | `LIKE '%abc'`, `ILIKE` |
| `IS NULL`, `IS NOT NULL` | `coalesce(name, …) = …` |
| numbers of any type: `cell > 9`, `cell > 9.5`, `cell > '9'` | calculations: `cell + 1 = 10`, `abs(cell) = 9` |
| `ts >= '2026-01-02' AND ts < '2026-01-03'`, and for times `ts::date = …` and `date_trunc('day', ts) = …` | `ts::date = …` and `date_trunc('day', ts) = …` if `ts` is a text |
| `AND`, `OR` and `NOT` of these | fields of a struct, elements of a list |

A query uses all CPUs, or at least 16 of them if it reads few rows and that is faster. On Linux,
`taskset -c 0-3 protium sql …` limits it to four.

### Queries with wrong results

DataFusion 56 has errors. It answers some queries wrongly, without a message:

| Query | What is wrong | Write instead |
|---|---|---|
| `FROM a \|> FULL JOIN b USING (k)`, `FROM a \|> RIGHT JOIN b USING (k)` | `k` is null in the rows that only `b` has | `SELECT * FROM a FULL JOIN b USING (k)` |
| `round(price * 1.005, 2)`, if `price` is a decimal | `price * 1.005` is a 64-bit float, so the result can be a cent too small | `round(price * 1.005::decimal(4, 3), 2)` |
| `(price, k) IN ((99999.99, 1), …)`, if `price` is a decimal | 99999.99 is not found | `(price, k) IN (('99999.99', 1), …)`, or `price = 99999.99 AND k = 1` |
| `ORDER BY price RANGE 0.15 PRECEDING`, if `price` is a `decimal(4, 1)` | 0.15 is rounded to 0.2 | `ORDER BY price::decimal(5, 2) RANGE 0.15 PRECEDING` |
| `a LEFT JOIN b USING (k) LEFT ANTI JOIN b USING (k) WHERE a.k > 1` | Rows are missing, because `b` is there twice | `… LEFT ANTI JOIN b AS c USING (k) …` |
| `WITH RECURSIVE … UNION …`, if two columns after the first one can be null | Rows are missing | `UNION ALL`, and `SELECT DISTINCT` from the result |
| `SELECT u.k, b.ts … GROUP BY u.k, b.ts \|> AGGREGATE … GROUP BY k, ts`, if `u` is the result of `GROUP BY k` and joined with `b` | Groups are missing | `SELECT * FROM (SELECT … GROUP BY u.k, b.ts) \|> AGGREGATE …` |

DataFusion has [a list of further ones](https://github.com/apache/datafusion/issues/28354).

## stats

```console
$ protium stats events.protium
File:     events.protium
Format:   v1
Writer:   protium 0.1.0
Size:     676 bytes total
  Schema header: 224 bytes
  Body:          146 bytes
  Footer:        306 bytes
Stripes:  1
Rows:     6

Per-column statistics:

| Column     | Type          |    Bytes |     % | Min                  | Max                  |
|------------|---------------|----------|-------|----------------------|----------------------|
| ts         | Utf8          | 49 bytes | 33.6% | 2026-01-01T08:00:00Z | 2026-01-03T07:15:00Z |
| user_id    | I64           | 19 bytes | 13.0% | 8                    | 42                   |
| event_type | Utf8          | 44 bytes | 30.1% | buy                  | view                 |
| amount     | Nullable<F64> | 34 bytes | 23.3% | 5.25                 | 19.9                 |
```

| Line | Meaning |
|---|---|
| Schema header, Body, Footer | The schema; the data; where the data is, with the smallest and largest values |
| Shared | Only if several columns or stripes have equal data. It is stored once, but counted for each of them |
| Bloom filters, Group | Only if the file has [Bloom filters](#stripes-memory-and-bloom-filters) or [columns that repeat together](#smaller-files) |

The values are stored in the file, so this is fast for large files too. Lists, structs, maps and
unions have none. The types `Date`, `Datetime`, `Time` and `Duration` are shown as numbers in the
unit of the column, dates since 1970 and times since midnight. Of long texts, only the start is
shown. `--no-values` leaves the values out, and `--json` prints everything as JSON, for other
programs.

## verify

```console
$ protium verify events.protium
OK: 4 column(s) × 6 rows (1 stripe(s)) — 'events.protium'
```

Reads everything in the file, compares all checksums and decodes every value. This includes what
queries use to skip rows, such as the smallest and largest values. A damaged column is a line with
`FAIL` and its name, and the exit status is 1. The other columns of such a file can still be read,
for example with [`slice`](#slice). One column at a time is in memory.

## slice

```console
$ protium slice events.protium -o subset.protium --columns ts,amount
OK: sliced 2 column(s) → 'subset.protium'
```

`--columns` names the columns in the order of the new file. The stored bytes are copied as they
are, so this is fast, and stripes, statistics and Bloom filters stay. The checksums are compared
before copying. The output can be the input: the new file replaces it when it is complete. For some
of the rows instead of some of the columns, use [`sql` with `COPY`](#write-the-result-to-a-file).

## compare

The table in this example comes with the [repository](../data/README.md):

```text
$ protium compare data/ucc-4g.parquet
| Codec  | Encoded bytes | Ratio vs raw |
|--------|--------------|--------------|
| zstd   |       769546 |      42.25× |
| lz4    |       771529 |      42.14× |
| snappy |       771838 |      42.12× |

Raw size: 32513254 bytes
```

Chooses the encodings for every column by measuring all rows, once with each compressor, and shows
the sizes. *Raw size* is the size of the values in memory, not of the input. Many columns of numbers
need none of the three compressors, so the lines are often close. `--codecs zstd,lz4` compares only
some of them, and `--delimiter` is for CSV files. The extension must be right. The whole input is in
memory, and no file is written.

## catalog

Many small files of the same kind can share one schema. With `--catalog`, `convert` stores the
schema in a directory, and the file has only its hash. This saves some hundred bytes per file:

```console
$ protium convert events.csv -o shared.protium --catalog schemas
wrote 'shared.protium'
$ protium convert shared.protium -o shared.csv --catalog schemas
wrote 'shared.csv'
$ protium catalog list schemas
cbe8f9affddffabb9c59ba40734e7ea206bb592eedeb31b121bbf8d198aa505d
$ protium catalog verify schemas
OK: 1 schema(s) registered — schemas
```

Such a file cannot be read without the directory. `convert`, `stats`, `verify` and `slice` have
`--catalog`; `sql` does not, so copy the columns that you need with `slice` first, which puts the
schema into the new file. `catalog verify` checks that readers can use all schemas, and names the
files of those that they cannot.

## Records in BER and DER

BER and DER are two binary encodings of ASN.1. The charging records of mobile networks are often in
BER. Such a file does not say what its bytes mean, so `convert` needs the ASN.1 modules that define
the records. PER and XER are not supported, and BER cannot be written.

The records of 3GPP TS 32.298 are defined in several modules, which are not part of Protium. Here,
`modules/` is a folder with those that the first one imports:

```bash
protium convert cdr.ber -o cdr.protium --asn1 GPRSChargingDataTypes.asn --asn1 modules/ --split
```

A small example with two kinds of records, without the bytes of `calls.ber`:

```console
$ cat calls.asn
Calls DEFINITIONS IMPLICIT TAGS ::= BEGIN
CallRecord ::= CHOICE { voice [0] VoiceRecord, data [1] DataRecord }
VoiceRecord ::= SET {
  servedIMSI [0] IMSI, calledNumber [1] MSISDN OPTIONAL,
  startTime [2] TimeStamp, duration [3] INTEGER }
DataRecord ::= SET {
  servedIMSI [0] IMSI, startTime [2] TimeStamp,
  address [4] Address OPTIONAL, volumes [5] SEQUENCE OF Volume }
Address ::= CHOICE { ipv4 [0] OCTET STRING, name [1] IA5String }
Volume ::= SEQUENCE { uplink [0] INTEGER, downlink [1] INTEGER }
TimeStamp ::= OCTET STRING (SIZE (9))
IMSI ::= OCTET STRING (SIZE (3..8))
MSISDN ::= OCTET STRING (SIZE (1..9))
END
$ protium convert calls.ber -o calls.protium --asn1 calls.asn --split
converting the type CallRecord; use --type to choose another one
wrote 'calls.voice.protium' (2 rows)
wrote 'calls.data.protium' (2 rows)
$ protium convert calls.voice.protium -o voice.csv && cat voice.csv
wrote 'voice.csv'
servedIMSI,calledNumber,calledNumber_type,startTime,startTime_offset,duration
460000123456789,491712345678,145,2024-05-01T10:34:56Z,120,61
460000987654321,,,2024-05-02T05:29:59Z,-330,5
```

| Option | What it does |
|---|---|
| `--asn1 PATH` | A file with ASN.1 modules, or a directory with `.asn` and `.asn1` files. Repeat it for every path, and start with the file that defines the records |
| `--type NAME` | The type of the records, such as `CallRecord`. Not needed if the first module has only one type that no other type uses |
| `--split` | Writes a file for every kind of record, with a column per component. Without it, all records are in one column of one file, in the order of the input. Needs a type that is a `CHOICE`, and does not work together with `--schema` |
| `--skip-unknown` | Leaves out records and components that the modules do not define, and prints how many. Without it they are an error |
| `--raw TYPES` | Keeps the bytes of these types, see below |

`protium infer-schema calls.asn` shows the columns without any data. There, `--import PATH` adds
other modules.

The records follow each other in the file. The file headers of 3GPP TS 32.297 are recognized. If
such a header counts more records than there are, or says that records were lost, there is a
warning. `cat *.ber | protium convert /dev/stdin --from ber …` puts several files into one.

### Types of ASN.1

| ASN.1 | Column |
|---|---|
| `INTEGER` | `I64`; `U64` or bytes if the module gives a range that needs it |
| `ENUMERATED` | `I64`: the number, not the name |
| `BOOLEAN`, `NULL`, `REAL` | `Bool`; `Bool`, true if it is there; `F64` |
| `UTF8String`, `IA5String` and similar, `OBJECT IDENTIFIER`, `UTCTime`, `GeneralizedTime` | text, as it is written |
| `OCTET STRING`, `BIT STRING`, `ANY`, `TeletexString` | bytes. A `BIT STRING` starts with the number of its unused bits |
| `SEQUENCE`, `SET` | `Struct` |
| `SEQUENCE OF`, `SET OF` | `List` |
| `CHOICE` | `Union` |
| `OPTIONAL`, `DEFAULT`, components of a `SEQUENCE` or `SET` after `...` | nullable. Default values are not filled in |

Some types of 3GPP are recognized by their names, if they are an `OCTET STRING`:

| Type | Column | Next to it |
|---|---|---|
| `TimeStamp` | datetime in UTC | `_offset`: local time minus UTC, in minutes |
| `IMSI`, `IMEI`, `TBCD-STRING` | digits as text | |
| `MSISDN`, `AddressString`, `ISDN-AddressString` | digits as text | `_type`: the kind of number, 145 is international |
| `BCDDirectoryNumber` | digits as text | `_type`, and `_presentation` |

In a list, or directly in a `CHOICE`, a value and what is next to it are a struct instead, such as
`{"time": …, "offset": 120}`.

A value that is not valid is an error. `--raw TimeStamp,IMSI` keeps the bytes of these types
instead. Other octet strings, such as IP addresses, are always bytes.

Not supported in modules: types that contain themselves, types with other types as parameters,
selection types (`a < T`), and names as tags.

## Messages

| Message | What to do |
|---|---|
| `cannot infer format from extension '.txt'` | Say what it is: `--from csv` |
| `neither --from nor --to is .protium` | Convert to `.protium` first, and then to the other format |
| `both --from and --to resolve to .protium` | Convert to Parquet first, and then back |
| `stream did not contain valid UTF-8`, `invalid UTF-8 in field` | Unpack the file, or change its encoding: `iconv -f latin1 -t utf-8` |
| `duplicate column name` | Give the columns different names in the first line |
| `row 1 has 3 fields, but the first line has 2` | Say what is between the fields: `--delimiter ';'`. Texts that contain it must be in quotes. In R, write the file with `row.names = FALSE` |
| `Disabled feature at compile time: flate2`, or `brotli` | The Parquet file uses gzip or Brotli. Write it again with zstd or snappy |
| `Codec 'snappy' is not supported/enabled` | Write the Avro file again with deflate |
| `There is no registered file format with ext parquet` | `COPY` in SQL writes only `.csv`, `.json` and `.arrow` |
| `these imported modules are missing` | Add the files of these modules with `--asn1` |
| `choose the type to convert with --type` | Name the type of the records, or start with the module that defines them |
| `the type does not define the tag` | In the first record: check `--type`. Later: the modules are of another version. `--skip-unknown` leaves such tags out |
| `not a valid TimeStamp` | `--raw TimeStamp` keeps the bytes |
