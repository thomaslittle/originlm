# A router for OpenCode tools: design only

**Not planned, no code.** This page says what a router would cost, so that nobody has to work it out again. [Contract v1](v1.md), section 12, uses a server of its own per chat instead.

## The idea

One shared OpenCode server knows one tool server: OriginLM's router. The router knows which chat calls and passes the call on to that chat's app, or refuses it. It would save one process per chat with tools.

## What it would need

| Part | Why it is needed | Cost |
|---|---|---|
| **A session key** | The router must know which chat is calling. OpenCode 2.6.4 puts the session's id in each call (`_meta["ai.opencode/sessionID"]`) itself; the model cannot set it, in 60 of 60 calls it was right, and a call from a wrong session was refused | It proves which chat calls, **not who made it call**: a chat with OpenCode's own tools can prompt another chat (`opencode.session.prompt`), whose call then carries the right id. Those tools must be forbidden |
| **Names per chat** | Everybody in the folder is offered every tool. Each chat's tools need their own names, and every other chat, the person's included, must forbid them | We cannot set rules for the person's own chats. They would still see the names, and only the router would refuse the call |
| **HTTP and SSE** | Apps bring tool servers over HTTP, with answers in one piece or as a stream | Pass both on, with progress, cancel, time limits and lost connections; keep each app's token apart |
| **Terminal** | A person who works in OpenCode's terminal in the same folder is on the same server | Their chats get names of tools that always refuse. That is visible clutter in someone else's program |
| **Questions back (elicitation)** | A tool server may ask the person something in the middle of a call | The router must carry the question to the right app and the answer back. A mistake here shows one app's question in another |
| **A list that changes** | Chats open and close while others run | OpenCode must be told each time, and running chats see the change |

## Compared

| | A server per chat | Router |
|---|---|---|
| Kept apart by | separate processes | our own code, right every time |
| Person's own chats | untouched | see names of tools |
| Cost per further chat | about 280 MB resident (500 MB private) and 1.7 s until the first reply | about 15 MB and 0.1 s |
| Person's own tool servers (two set up, start not forbidden) | started again for every chat: 12 processes for 4 chats | started once: 3 processes for 4 chats |
| The same, forbidden by a policy | none: 4 processes for 4 chats | none: 1 process |
| Later replies | 0.05 s | 0.05 s |
| New code | small | a proxy with sessions, streams and questions |
| If it breaks | one chat | every chat with tools |

## When to look again

- OpenCode lets a session bring its own tool servers: then neither is needed.
- People keep many OpenCode chats with tools open at once, so that memory becomes a problem. A router for chats without OpenCode's own tools would be the safe first step.

The numbers are medians of three runs on one Windows computer on 2026-12-23, OpenCode 2.6.4, with a fixture model.
