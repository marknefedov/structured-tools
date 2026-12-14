# Finding call sites in Bevy and rust-analyzer

Use [compact incoming calls](mcp.md#call-lines-by-file) for questions about
**where** a function is called. Keep the full response for caller names and
precise ranges. Use `referencing_symbols` for uses beyond calls.

## What changed the answers?

We tested 16 targets in each repository. For each target, Astra 6.3 had to
count distinct call-site lines across the repository, count the files
containing those calls and list the exact lines in a specified file. All
three answers had to match. The [earlier reading test](../README.md#astra-63-code-navigation)
asked only the first two questions for half of these targets.

| Evidence | Default Cargo features | With four Bevy features | Evidence tokens with four features |
| --- | ---: | ---: | ---: |
| Compact references | 28/32 | 32/32 | 8,082 |
| Call lines grouped by file | 28/32 | 32/32 | 4,106 |
| Grouped lines plus totals (experiment) | 28/32 | 32/32 | 4,491 |

Grouping reduced reading volume. Adding totals cost another 385 tokens
without changing any answer. The accuracy gain came from indexing the
right code. The default configuration missed seven lines across four
methods. [These Cargo features](configuration.md#cargo-features) restored them.

| Bevy module | Affected methods on `App` | Missing lines |
| --- | --- | ---: |
| [CI testing](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_dev_tools/src/ci_testing/mod.rs) | `is_plugin_added` | 2 |
| [Meshlets](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_pbr/src/meshlet/mod.rs) | `get_sub_app_mut` | 1 |
| [DLSS](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_anti_alias/src/dlss/mod.rs) | `sub_app_mut`, `sub_app` | 4 |

The features were chosen after inspecting the misses. This is a targeted
retest. Agents did not discover the configuration on their own.

## Tool output

With the four features enabled, the compact call results matched the source
key for all 323 distinct target, file and line combinations. The full
hierarchy includes caller details. Reference lists can also include imports.

| Successful MCP text payloads | Bevy | rust-analyzer | Total tokens |
| --- | ---: | ---: | ---: |
| Full `incoming_calls` | 28,031 | 14,253 | 42,284 |
| Compact `referencing_symbols` | 4,730 | 2,810 | 7,540 |
| Compact `incoming_calls` | 2,456 | 1,108 | 3,564 |

These counts exclude question labels. The evidence table includes them.
Full results include absolute paths, so checkout locations affect the totals.
We used tiktoken's `o200k_base` on Linux x86-64 with rust-analyzer 1.100.1.
Neither table measures total model usage, cost, latency or editing success.

## Tool selection and server support

Shortening repeated argument descriptions reduced the serialized 24-tool
catalog from 5,504 to 4,674 tokens. In a separate check, two fresh Astra
agents each saw one catalog and proposed MCP invocations for 16 requests.
Both selected the intended tools for all 16. With the new catalog, Astra
chose compact output for both file-and-line requests and full output for
caller names. Clients decide how much of the catalog enters model context.

We also tested a small project per language with two calling files, an
unrelated symbol of the same name and a string containing the name. After
indexing, compact `incoming_calls` returned the two expected lines with
rust-analyzer, gopls, clangd, typescript-language-server, Pyright,
BasedPyright, Pyrefly and ty. On this fixture pylsp and Jedi Language
Server rejected call hierarchy requests. `referencing_symbols` returned
the expected uses on all ten servers after filtering a declaration
echoed by Jedi. This checks one example per server.

## How to repeat the comparison

Check out the revisions linked below. Query each name in its defining file
with the three MCP formats above. Run Bevy first with default Cargo features,
then with the four project-specific features. Restart the server between
configurations and wait for indexing. Count the text of one successful
response per target and format.

- [Bevy App](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_app/src/app.rs)
  — `set_runner`, `plugins_state`, `sub_apps_mut`, `insert_sub_app`,
  `remove_sub_app`, `edit_schedule`, `should_exit`, `is_plugin_added`,
  `get_sub_app`, `get_sub_app_mut`, `sub_app_mut`, `sub_app`,
  `get_added_plugins`, `add_boxed_plugin`, `init_schedule`, `set_error_handler`.
- [rust-analyzer syntax](https://github.com/rust-lang/rust-analyzer/blob/ff273878e4617eb21b16406673b1fa4faa5b6632/crates/syntax/src/algo.rs)
  — `ancestors_at_offset`, `skip_whitespace_token`, `least_common_ancestor`,
  `least_common_ancestor_element`, `neighbor`, `previous_non_trivia_token`,
  `next_non_trivia_token`, `non_trivia_sibling`.
- [rust-analyzer IDE helpers](https://github.com/rust-lang/rust-analyzer/blob/ff273878e4617eb21b16406673b1fa4faa5b6632/crates/ide-db/src/helpers.rs)
  — `pick_best_token`, `pick_token`, `mod_path_to_ast`,
  `mod_path_to_ast_with_factory`, `visit_file_defs`, `lint_eq_or_in_group`,
  `is_editable_crate`, `get_definition`.

We built a separate answer key from whole-word Rust source matches. We
checked call syntax and excluded declarations, comments, imports and unrelated
methods with the same name. Tests, examples and conditional code counted.
For each target we asked about the file with the most call lines, breaking
ties by path, or the defining file for zero calls.

Six fresh agents at medium reasoning each read one 32-question batch with
one format and configuration. No extra searches or scripted counting were
allowed. For these examples, agents reading compact references were told
that entries ending in `-` were imports. In general that marker means only
that no enclosing symbol was found. The grouped batches used a projection
of real call hierarchies. We then verified that the compact MCP output
matched the projection. These selected questions cover one navigation task.
