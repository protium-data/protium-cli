//! `protium sql` — run SQL over `.protium` files via DataFusion.
//!
//! Each positional file argument is registered as a DataFusion table. By
//! default the table name is derived from the filename stem (e.g. `hits_1.protium`
//! → `hits_1`). Override with `name=path.protium` syntax.

use std::collections::HashMap;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use datafusion::arrow::record_batch::RecordBatch;
use datafusion::common::TableReference;
use datafusion::common::config::ConfigNonZeroUsize;
use datafusion::datasource::listing::ListingTableUrl;
use datafusion::error::DataFusionError;
use datafusion::logical_expr::LogicalPlan;
use datafusion::prelude::SessionConfig;
use protium::ProtiumError;
use protium_datafusion::{ProtiumTableProvider, create_logical_plan, session_context};
use url::Url;

use super::convert::Output;

/// A parsed `name=path.protium` or bare `path.protium` argument.
struct TableArg {
    name: String,
    path: PathBuf,
}

/// Parse a single file argument.
///
/// Accepts either `name=path.protium` (explicit table name) or a bare path whose
/// table name is derived from the file stem. The path of a file that exists can have a `=`.
fn parse_table_arg(raw: &str) -> anyhow::Result<TableArg> {
    if let Some((name, path)) = raw.split_once('=')
        && !Path::new(raw).exists()
    {
        let name = name.trim();
        // As in SQL, the quotes around a name are not a part of it.
        let quoted = name.strip_prefix('"').and_then(|n| n.strip_suffix('"'));
        let name = quoted.map_or(name.to_owned(), |name| name.replace("\"\"", "\""));
        if name.is_empty() {
            bail!("table arg '{raw}': empty name before '='");
        }
        return Ok(TableArg {
            name,
            path: PathBuf::from(path.trim()),
        });
    }

    let path = PathBuf::from(raw);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("table arg '{raw}': cannot derive table name from path"))?;
    if stem.is_empty() {
        bail!("table arg '{raw}': filename stem is empty");
    }
    Ok(TableArg {
        name: stem.to_owned(),
        path,
    })
}

/// The file that a `COPY` writes. After an error, DataFusion leaves an empty file or a part of
/// the result, so `plan` writes to a temporary file until [`Output::commit`].
fn copied_file(plan: &mut LogicalPlan) -> anyhow::Result<Option<Output>> {
    let LogicalPlan::Copy(copy) = plan else {
        return Ok(None);
    };
    let url = ListingTableUrl::parse(&copy.output_url)?;
    // The others are directories, where every `COPY` creates files with new names.
    let is_file = url.file_extension().is_some() && copy.partition_by.is_empty();
    let Some(path) = url.get_url().to_file_path().ok().filter(|_| is_file) else {
        return Ok(None);
    };
    let output = Output::new(&path);
    if let Some(Ok(temporary)) = output.temporary().map(Url::from_file_path) {
        copy.output_url = temporary.into();
        if path.exists() {
            // An error if the file is write-protected.
            output.create()?;
        }
    }
    Ok(Some(output))
}

/// An error about a name that exists with other capital letters advises to use double quotes or
/// an option. Neither changes anything here.
fn without_advice(error: DataFusionError) -> anyhow::Error {
    let message = error.to_string();
    let is_advice = |line: &str| line.starts_with("Column names are case sensitive.");
    if !message.lines().any(is_advice) {
        return error.into();
    }
    let lines = message.lines().filter(|line| !is_advice(line));
    anyhow::Error::msg(lines.collect::<Vec<_>>().join("\n"))
}

/// Bytes of the stack for planning. DataFusion does that with functions that call themselves for
/// every part of a query. Programs write queries with a thousand of them, such as a long `UNION`,
/// for which the 8 MB of the main thread are too few.
const STACK_SIZE: usize = 64 << 20;

/// How many expressions and subqueries can be inside of each other. The default of 51 is for
/// smaller stacks, and allows only 24 subqueries in `FROM`, because each of them counts twice.
const MAX_DEPTH: usize = 100;

/// Run a SQL query against one or more `.protium` files.
///
/// Parses the file list, registers each file as a DataFusion table, executes
/// the query, and pretty-prints the results to stdout.
pub fn run(query: &str, files: &[String]) -> anyhow::Result<()> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("sql".into())
            .stack_size(STACK_SIZE)
            .spawn_scoped(scope, || run_query(query, files))
            .context("starting a thread for the query")?
            .join()
            .unwrap_or_else(|panic| resume_unwind(panic))
    })
}

fn run_query(query: &str, files: &[String]) -> anyhow::Result<()> {
    // 1. Parse all file args.
    let table_args: Vec<TableArg> = files
        .iter()
        .map(|s| parse_table_arg(s))
        .collect::<anyhow::Result<_>>()?;

    // Reject duplicate names.
    let mut paths: HashMap<&str, &Path> = HashMap::new();
    for TableArg { name, path } in &table_args {
        if let Some(other) = paths.insert(name, path) {
            bail!(
                "duplicate table name '{name}' for '{}' and '{}'; use name=path to give one of \
                 them another name",
                other.display(),
                path.display()
            );
        }
    }

    // 2. Build SessionContext + register each file.
    //
    // Disable identifier normalization so `SELECT EventTime FROM ...` finds
    // the column literally named `EventTime` instead of being lowercased to
    // `eventtime` per SQL-standard default. Real-world `.protium` files (Parquet
    // imports, ClickBench, Avro) routinely carry PascalCase / camelCase
    // column names, and the lowercased form would never match. The user can
    // still force lowercase by writing `"event_time"` explicitly.
    let mut config = SessionConfig::new();
    let options = &mut config.options_mut().sql_parser;
    options.enable_ident_normalization = false;
    options.recursion_limit = ConfigNonZeroUsize::try_new(MAX_DEPTH)?;
    let ctx = session_context(config);
    let schema_in_catalog = |_: &_| {
        Err(ProtiumError::Format(
            "the file has its schema in a catalog, which sql cannot read. `protium slice` with \
             --catalog and all columns in --columns writes a file that sql can read"
                .into(),
        ))
    };
    for ta in &table_args {
        let provider = ProtiumTableProvider::try_new_with_catalog(&ta.path, schema_in_catalog)
            .with_context(|| format!("opening '{}' as table '{}'", ta.path.display(), ta.name))?;
        // A string would be parsed: `a.b` is the table `b` in the schema `a`.
        let name = TableReference::bare(ta.name.as_str());
        ctx.register_table(name, Arc::new(provider))
            .with_context(|| format!("registering table '{}'", ta.name))?;
    }

    // 3. Run the query on all cores.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building Tokio runtime for SQL execution")?;

    let batches = runtime
        .block_on(async {
            let plan = create_logical_plan(&ctx.state(), query).await;
            let mut plan = plan.map_err(|e| match e {
                // Its own message is easier to read than `ParserError("...")`.
                DataFusionError::SQL(e, _) => anyhow::Error::new(e),
                e => without_advice(e),
            })?;
            let output = copied_file(&mut plan)?;
            let df = ctx.execute_logical_plan(plan).await?;
            let schema = Arc::new(df.schema().as_arrow().clone());
            let mut batches = df.collect().await?;
            output.map_or(Ok(()), Output::commit)?;
            // Shows the columns, also of a result without rows.
            batches.push(RecordBatch::new_empty(schema));
            anyhow::Ok(batches)
        })
        .context("executing SQL query")?;

    // 4. Pretty-print results to stdout.
    let formatted = datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .context("formatting result batches")?;
    super::stdout::print(|out| writeln!(out, "{formatted}"))
}
