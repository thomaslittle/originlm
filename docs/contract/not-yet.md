# Contract tests that do not pass yet

The tests in `crates/originlm-service/tests/contract_v1.rs` read this table. A test in the first table must fail, and at exactly the point named here. If it passes, or fails anywhere else, CI is red until this table is right again. A test that is in neither table must pass. The steps are in [v1-tests.md](v1-tests.md).

## Written, and failing for a known reason

| Test | Stops at | Why | Cured by |
|---|---|---|---|
| `contract_v1_01` | `route_gone` | A new look drops the route of a program that is gone | catalog, part 1 |
| `contract_v1_03` | `route_id_changed` | The route id contains the program's path | route ids and aliases |
| `contract_v1_05` | `cached_tokens_ignored` | The estimate knows only input and output | tokens and cost |
| `contract_v1_10` | `busy_and_sent_look_alike` | Both refusals are `CONFLICT` with the same words | the conversation stays |
| `contract_v1_11` | `refusal_names_nothing` | Rights are per provider, and a refusal names no route or purpose | consent and terms |

## Not written yet

They need a method that does not exist. Each is written together with the change that brings it.

| Test | Waits for |
|---|---|
| `contract_v1_02` | catalog, part 2 |
| `contract_v1_06` | the list of connections |
| `contract_v1_07` | catalog, part 2 |
| `contract_v1_09` | catalog, parts 2 and 3 |
| `contract_v1_forbidden` | consent and terms |
