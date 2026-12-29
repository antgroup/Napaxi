# Local A2A over xChannel

Local A2A and xChannel are intentionally layered, not merged.

- A2A owns peer identity, pairing trust, task envelopes, signatures, task
  status, and local transport delivery.
- xChannel owns inbound/outbound queues, route resolution, channel-agent
  session execution, acknowledgements, and delivery audit.
- Local transport owns LAN/BLE/Wi-Fi Direct style device-to-device movement.

The first end-to-end path is:

1. Device A sends an A2A `task_request` to a trusted local peer.
2. Device B verifies and records the A2A task.
3. Device B asks the user to accept the task.
4. Accepting submits the task as a `local_a2a` xChannel inbound message.
5. The channel-agent bridge resolves the bound Agent and records the isolated
   model reply in a channel transcript.
6. The `local_a2a` provider converts the channel outbound reply into an A2A
   `task_result` and sends it back to Device A.
7. Device A records the result in the A2A task ledger.

The user-facing primary commands are:

- `/a2a ask <peer> <task>` to delegate work.
- `/a2a accept <taskId>` to confirm and execute a received task through
  `local_a2a`.

Debug commands such as `/a2a run`, `/a2a answer`, `/a2a progress`, and
`/a2a result` remain available for diagnosis, but they are not the product
flow.

## Peer execution policy

The receiving host confirms each task before calling `runTask` or submitting
a `local_a2a` inbound. Pairing authenticates a peer. Risk and acceptance hints
in a request cannot grant permission. The Flutter demo records requests in
the inbox, including while the chat page is closed. Use `/a2a inbox` and
`/a2a accept <number>` to reply.

Both paths require `napaxi.a2a.local` and use the configured model for one
reply. Core sends only the peer message (including any conversation context
supplied by the peer) and supported inline content. No tools, external agent
engines, owner system prompt, local history, workspace or memory participate
in the reply. A returned tool call fails the task. The transcript is for
display only. Direct runs allocate a fresh A2A session regardless of the
requested session mode.

Attachments may supply text or inline base64 PNG, JPEG, WebP or GIF data.
Core considers up to 20 items with a combined 12 MiB budget for text and
encoded images. Local paths, sandbox references and URLs never grant access
to files. Hosts can display verified local transfers separately.
