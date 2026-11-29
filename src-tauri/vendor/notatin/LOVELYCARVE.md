# LovelyCarve integration

notatin 1.0.1 source from strozfriedberg/notatin at ae3a70611bc37b2ca04637671ceb14ccab9d5a87 (Apache-2.0).

Synchronized source and manifest, including nom 8, thiserror 2 and current copyright notices. Cargo.toml.orig records that source manifest.

Local patch: `Parser::find_free_keys_and_values` (`src/parser.rs`) scans the hive bins up to the first hive bin's offset plus the base block's hive bins data size. Upstream compared the file offset with the size alone, so deleted-key and deleted-value recovery never scanned the last hive bin, and nothing at all in a hive with a single bin. Upstream tests that count recovered cells (`test_reg_logs_no_filter`, `test_parser_primary_deleted`) predate the fix; they need upstream's `test_data/`, which is not vendored.

Upstream audit and verification commands: [../UPSTREAM.md](../UPSTREAM.md).
