#!/usr/bin/env bash
# Checks that a built program works on this computer: converts 100,000 rows of CSV, verifies the
# file, asks it with SQL, and gets the same CSV back, also by way of Parquet.
#
# Usage:
#   scripts/smoke-test.sh target/release/protium
set -euo pipefail

if [[ $# != 1 ]]; then
    echo "usage: $0 <program>" >&2
    exit 2
fi
program=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
cd "$(mktemp -d)"

# Whole numbers, texts with many and with few different values, and fractions.
awk 'BEGIN {
    print "id,time,cell,signal"
    for (i = 0; i < 100000; i++)
        printf "%d,2026-01-%02dT08:%02d:%02dZ,cell %d,-%d.%d\n",
            i, 1 + i / 5000, i / 60 % 60, i % 60, i * i % 11, 70 + i % 41, 1 + i % 9
}' > rows.csv

"$program" --version
"$program" convert rows.csv -o rows.protium
"$program" verify rows.protium
"$program" sql "COPY (
        SELECT cell, count(*) AS n, sum(id) AS ids, min(signal) AS low, max(time) AS last
        FROM rows WHERE id >= 50000 GROUP BY cell ORDER BY cell
    ) TO 'found.csv'" rows.protium
# DuckDB finds the same in the CSV file.
diff found.csv - << 'END'
cell,n,ids,low,last
cell 0,4545,340865910,-110.9,2026-01-20T08:59:56Z
cell 1,9090,681731820,-110.9,2026-01-20T08:59:57Z
cell 3,9092,681881816,-110.9,2026-01-20T08:59:51Z
cell 4,9091,681831819,-110.9,2026-01-20T08:59:58Z
cell 5,9091,681831817,-110.9,2026-01-20T08:59:52Z
cell 9,9091,681831818,-110.9,2026-01-20T08:59:59Z
END

"$program" convert rows.protium -o rows.parquet
"$program" convert rows.parquet -o again.protium
"$program" convert again.protium -o again.csv
cmp rows.csv again.csv
echo "$1 works"
