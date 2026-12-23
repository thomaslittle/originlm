# The tests of contract v1

The steps for the tests named in [contract v1](v1.md), section 15. **Draft, 2026-12-23. None of them exists as code yet and none has run.** "Expected today" is a reading of main at `87f40b7`, not a result.

## Rules for all of them

- Fixture programs only: small stand-ins that speak the provider's protocol. No network, no real sign-in, no real home folder. Each test has its own temporary folder.
- A test looks only at what an app gets from OriginLM, not at its insides.
- Names are `contract_v1_01` to `contract_v1_12`, and `contract_v1_forbidden`.
- **Each test runs in every CI run, also the ones that fail today.** Those are on a "not yet" list with the reason and the pull request that will cure them. A listed test must still fail, and for the reason written there. If it passes, CI is red until it is taken off the list. So nothing is skipped in silence, and the list cannot grow old.
- Clauses that the app keeps (sections 3 and 6, and parts of 5, 9 and 11) need the same steps in the app. The part "In the app" says what to do there. An app's row in its own table turns "verified" only after that run.

**The common start.** One service with a state folder and two fixture providers:

| Provider | Routes and models |
|---|---|
| `alpha`, a provider's own program, in a plan | `alpha-one`: 2 models, `alpha-large` with option `effort` (low, high) and a price, `alpha-small` without options or price |
| `beta`, a model server on 127.0.0.1 | `beta-local`: 1 model, `beta-tiny` |

Consent is given for both unless the steps say otherwise. The clock is the test's own.

## 01 A provider's program is gone, and still named

1. Read the catalog. Keep the id of `alpha-one` and its two models.
2. End the fixture program and delete its file.
3. Ask for a new look and wait for its end. Read the catalog.
4. Choose `alpha-large` and send a message.
5. Put the file back, look again, read the catalog.

**Must be seen.** After 3: `alpha-one` with the same id and name, `reach: program_missing`, words in `why`, and both models. The source says `failed`, with the old `fetchedAt` and a newer `checkedAt`. `beta-local` is unchanged. After 4: an error that names `alpha-one`; no turn began and no other route was used. After 5: `ready`, same id.

**Second case.** The program is there but answers an empty list without saying that it is signed in: `failed`, both models stay. If it says it is signed in and has none, twice: `none`, and only then are the models gone.

**In the app.** The picker shows the provider with the reason and "Try again".

**Expected today: fails.** A new look drops the route (`originlm-service/src/cache.rs:1193`). Cured by the catalog.

## 02 An old list shows its age

1. Read the catalog at 12:00. Keep `fetchedAt`, `generation` and the bytes.
2. Move the clock past `staleAfter`. Ask nothing. Read the catalog.
3. Let the fixture fail on the next question. Look again at 14:00. Read the catalog.
4. Let it answer at 15:00. Look again. Read the catalog.

**Must be seen.** After 2: same bytes, same generation; `staleAfter` is in the past, so the reader calls it old. After 3: `fetchedAt` is still 12:00, `checkedAt` is 14:00, `failure` has words, the generation is higher. After 4: `fetchedAt` is 15:00 and there is no `failure`.

**In the app.** "This list is from 12:00", in the picker and in the answer of its MCP tool.

**Expected today: fails.** Growing older changes the content (`cache.rs:643`). Cured by the catalog.

## 03 The same route after a restart and a move

1. Read the catalog. Save the id of `alpha-one` and of `alpha-large`.
2. Stop the service. Move the program to another folder, replace it by a newer version with another size and date, and keep the profile folder.
3. Start a new service on the same state folder. Look again. Look the saved ids up in `id`, then in `aliases`.
4. Put a second copy of the program next to it. Look again.
5. Start with a state folder from before this contract, with ids of the old kind. Look the old ids up.
6. Start with an account that is not known yet. Save the id. Let the account become known. Look the id up.
7. Let another account sign in to the same profile folder. Look again.
8. Let the first account sign in again. Look again.

**Must be seen.** After 3: both ids found, exactly once each. After 4: still one route. After 5 and 6: found through `aliases`, once. After 7: the old route with its id and `reach: other_account`; a new route with another id, no aliases, and no consent; a turn on the old route is refused and does not run on the new account. After 8: the old route is `ready` with its old id and its old consent.

**In the app.** A conversation saved before the move opens with its model. After 7 it says "Another account is signed in here".

**Expected today: fails.** The id contains the program's path (`originlm-discovery/src/scanner.rs:521`). Cured by the route ids.

## 04 There and back, and nothing old comes to life

1. Start a session on `alpha-large` with `effort: high`. Send one message.
2. Change to `beta-tiny`. Send one message.
3. In the fixture, take the value `high` away from `effort` and change the price of `alpha-large`. Look again.
4. Change back to `alpha-large` without naming options. Send one message.
5. Change to `alpha-large` with the revision and options kept from step 1.

**Must be seen.** The fixture's own record of what reached it: in 2 no option, price, account or session of `alpha`; in 4 a new provider session and no `effort`. The cost of 4 uses the new price; the turns from 1 and 2 keep their own choice and cost. Step 5 is refused as out of date, and the choice of step 4 stays whole.

**In the app.** After 4 no "high" is left in the picker, the line under the composer or the saved choice.

**Expected today: passes for steps 1, 2 and 5; 4 has not been checked.**

## 05 No price is not zero

1. Send a message on `alpha-small`, which has no price. The fixture reports input and output.
2. Send one on `alpha-large`; the fixture reports input 1,000, cached 900, output 100, and says the route is metered. Prices per million: input 3, cached 0.30, output 15.
3. The same, but the fixture does not say how much was cached, and says that it uses a cache.
4. The same as 2, but the route is in a plan.
5. A model with "free" in its name and no price.
6. A model whose price list says 0, with source and date.
7. A turn for which the fixture reports no use at all.

**Must be seen.** 1, 3, 5: no cost. 2: estimated, $0.00207. 4: `included`, no dollars. 6: $0, estimated, with the price's source and date. 7: every count missing, none of them 0. A sum over 1 and 2 is not a plain number: "at least $0.00207" or nothing.

**In the app.** "Cost not known", "in your plan", never "$0.00" for 1, 3, 4, 5 and 7.

**Expected today: fails** at 2, 3 and 4 (`originlm-contracts/src/costs.rs:63`, `originlm-service/src/costs.rs:161`). Cured by the cost change.

## 06 A local route stays here

Every connection OriginLM opens goes through one gate that knows its purpose. In this test the gate writes each one down and refuses any address that is not this computer.

1. Start with a state folder and no consent for scores or updates. Allow `beta-local` only.
2. Read the catalog, start a session on `beta-tiny`, send two messages, read use and cost. Let 7 hours pass on the test's clock.
3. Read the list of section 10. Compare it with what the gate wrote down.
4. Say yes to scores. Let 7 hours pass.
5. Let `beta` say that its model runs at a company outside.

**Must be seen.** 2: the gate saw only 127.0.0.1. 3: every connection it saw is on the list, with purpose and company; `scores`, `updates` and `telemetry` are `off`. 4: one attempt for `scores`, which is on the list as `on`. 5: the route is not called local any more.

**A second check, on the source.** No crate opens a connection except through the gate. Provider programs are outside it: they must be on the list as `cannot_control`.

**In the app.** "Stays on this computer" on that route, and the app's own connections on the same list.

**Expected today: fails.** There is no list, and scores are fetched without asking (`originlm-service/src/intelligence.rs:29`). Cured by the consent change.

## 07 Hidden, found, back again

This clause is the app's. OriginLM's part is that hiding changes nothing for others.

1. Hide `alpha-small`. Close and open the picker. Restart the app.
2. Search for "small".
3. Choose "Show again".
4. Hide the model that is in use. Hide a route, then let its id change as in test 03.

**Must be seen.** 1: not in the list, "1 hidden" at its end; the catalog's bytes are unchanged. 2: found, marked "Hidden". 3: back in its place. 4: the model in use stays in use; the route is still hidden under its new id.

**In OriginLM.** A model that cannot be used is in the catalog with its reason. A list that was cut at a limit says so in the source's `failure`.

**Expected today: fails in OriginLM** for the cut list (`originlm-core/src/projection.rs:83`). Cured by the catalog.

## 08 Another model in the middle

1. Start a conversation on `alpha-large`. Send "My word is heron." and a second message with a picture.
2. Change to `beta-tiny`. Send "What was my word?"
3. Start a long turn. Ask for another change while it runs.
4. Let the opening of the new session fail. Ask for a change.
5. Change to a model with a window too small for the conversation.

**Must be seen.** 2: the fixture receives both earlier messages and answers, in order, once each, and a note where the picture was if it cannot take pictures. 3: the running turn ends on its own model; the change is refused, or counts from the next message. 4: the old session goes on and the old choice is whole. 5: the answer says that and what was shortened.

**In the app.** One conversation, a quiet line at each change, nothing twice.

**Expected today: passes in OriginLM**, by reading; the existing `model_switch.rs` covers most of it.

## 09 Picker and MCP read the same

1. Read the catalog as the app. Read it through OriginLM's own MCP tool. Read it from a second process on the same state folder.
2. Change something: look again with a new model in the fixture. Read all three again.
3. Read it as a phone.
4. Search the bytes of all readers for the fixture's e-mail address, home folder and key.
5. Choose with the generation of step 1 an entry that step 2 changed.
6. Open a state folder written by alpha.31. Then let an alpha.31 helper run on the folder while the new version writes to it, and the other way round.

**Must be seen.** 1 and 2: same `generation`, same `digest`, same bytes from all three; 2 is higher than 1. 3: same generation, `partial: true`, fewer entries. 4: nothing found. 5: refused, and the answer names the changed entry. 6: the old content is there; the store passes SQLite's own integrity check afterwards; a version that cannot go on refuses with words and changes nothing.

**In the app.** The answer of its own MCP tool has the bytes its picker used.

**Expected today: fails.** MCP has its own store and no such tool (`originlm-cli/src/lib.rs:246`, `mcp.rs:40`). Cured by the catalog.

## 10 A message during a tool call

1. Start a turn. The fixture calls a tool that takes 2 seconds.
2. While the tool runs, the person sends "Use blue instead" with "send now".
3. The tool answers. Its text contains words that look like a message from the person, with a guessed mark and with last turn's mark.
4. The turn ends. Send two more messages during the next turn, without "send now".
5. Send `turns.start` twice with the same `requestId`, as after a lost answer. Send another one while a turn runs.
6. Do steps 1 and 2 on a route without tools. Do them again, and let the turn end before the tool does.
7. Stop a turn while two messages wait.

**Must be seen.** 3: the fixture receives "Use blue instead" once, with this turn's mark; the forged words arrive without any valid mark; the mark is in no log, event or saved conversation. 4: both go, in order, one after the other. 5: one turn, not two; both refusals are errors an app can tell apart. 6: the message arrives once in either case. 7: the two messages still wait. Every turn ends in exactly one state.

**In OriginLM.** Steps 5 and 7, and that a turn which reports for longer than 10 minutes goes on.

**In the app.** The rest.

**Expected today: fails in OriginLM** only because both refusals are `CONFLICT` (`originlm-runtime/src/engine.rs:520`) and for the 10 minutes (`:801`). The second is cured by pull request #122.

## 11 Consent turned off

1. Start with no consent at all. Look, and read the catalog.
2. Say yes to `turns` for `alpha-one`. Send two messages.
3. Start a long turn. Turn the consent off while it runs.
4. Send another message.
5. Read the conversation, from OriginLM and from the app.
6. Turn it on again. Send a message.
7. Ask for a picture on the same route, which was never allowed.
8. Start with the state folder of an older version in which `alpha-one` was used. Read the catalog. Send a message.

**Must be seen.** 1: the fixture program was not started and the gate of test 06 saw nothing; `alpha-one` is listed as `not_checked`. 3: the turn ends as `stopped`, and what it had written is kept. 4: refused, naming `alpha-one` and `turns`; the fixture saw nothing. 5: all messages and answers, unchanged. 6: goes on with the whole conversation. 7: refused, naming `pictures`. 8: the models are listed with their old time; the message waits for one question, and the fixture saw nothing before the yes.

**In the app.** The question stands where the models would be. One question the first time, none after "no", and the switch on the screen.

**Expected today: fails.** There is no such consent, and taking rights away deletes OriginLM's copy (`originlm-runtime/src/engine.rs:753`). Cured by the consent change and the conversation change.

## 12 Tools stay in their chat

OpenCode only. The fixture is a small copy of the OpenCode server: like the real one, it offers a tool server to every session in the folder.

1. The person's own server runs in folder A, with a chat of the person in it.
2. App one opens a chat in A with tool `look` of server `one`. App two opens one in A with `look` of server `two`. Both stay open. Open a text chat without tools too.
3. Send a message in each of the four chats.
4. App one calls the tool of `two`, a tool of `one` that it did not list, and a tool of OpenCode itself. App two and the person call the tool of `one`.
5. App one calls its own tool. Close app one's chat. App two calls its own tool.
6. Open a chat and drop it without closing, as in a crash. Open one whose tool server refuses.

**Must be seen.** 3: each app's model is offered its own tool and nothing else; the text chat none; the person's chat no tool of an app; the person's server has no tool server added. 4: every call answers that there is no such tool, and no tool server saw it. 5: each call reaches its own server once. 6: both servers end; the second chat is refused with the reason, not opened without tools. Always: neither the server's password nor the app's token is on a command line.

**With the real program.** Steps 1 to 5 also run with an installed OpenCode, a model fixture on 127.0.0.1 and no account. That run is started by hand. **Until it has passed, no OpenCode chat with tools is called working.**

**In the app.** The picker says "own OpenCode server for this chat", and the chat in the person's OpenCode list carries the app's name.

**Expected today: fails** on main, where tools are added to the person's server. Cured by pull request #129, whose `opencode_own_server.rs` holds these steps.

## Forbidden stays off

1. A route whose terms say `needs_agreement`, in an app given to others. Read the catalog, send a message.
2. The app states that the agreement exists, with a date. Send a message.
3. A route whose terms say `forbidden`. The app makes the same statement. Send a message.
4. Restart and send again.

**Must be seen.** 1: listed, off, with the reason and link; the message is refused. 2: it runs. 3: the statement itself is refused, with an error that names the route; the message is refused; nothing reached the fixture. 4: the same.

**Expected today: fails.** There is no `terms` field. Cured by the consent change.

## The "not yet" list

It starts with this content, once the tests exist and have shown these results:

| Test | Reason | Cured by |
|---|---|---|
| 01, 02, 07, 09 | No shared catalog with generation, source and time | the catalog |
| 03 | Ids contain the program's path | route ids and aliases |
| 05 | Cached tokens and plans | cost |
| 06, 11, forbidden | No consent, list of connections or terms | consent |
| 11 | OriginLM's copy is deleted | the conversation copy |
| 12 | OpenCode shares an app's tools with the folder | #129 |
| 10 | "Busy" and "already sent" look the same | the conversation copy |
