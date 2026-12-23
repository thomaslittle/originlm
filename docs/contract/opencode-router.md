# A router for OpenCode tools: design only

**Not planned, no code.** This page says what a router would cost, so that nobody has to work it out again. [Contract v1](v1.md), section 12, uses a server of its own per chat instead.

## The idea

One shared OpenCode server knows one tool server: OriginLM's router. The router knows which chat calls and passes the call on to that chat's app, or refuses it. It would save one process per chat with tools.

## What it would need

| Part | Why it is needed | Cost |
|---|---|---|
| **A session key** | The router must know which chat is calling. OpenCode gives a tool server one address and one set of headers per folder, not per session. Whether a call carries the session's id was **not checked**. If it does not, the router cannot tell two chats apart, and the design fails | First thing to check; it decides everything |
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
| Cost per chat | one process, and its start | almost none |
| New code | small | a proxy with sessions, streams and questions |
| If it breaks | one chat | every chat with tools |

## When to look again

- OpenCode lets a session bring its own tool servers: then neither is needed.
- Measured memory or start time of the servers is a real problem for people. It has **not been measured**.
