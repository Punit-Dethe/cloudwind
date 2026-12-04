# Cloudwind phone outbox

PC-to-phone Quick Send uses the existing LAN server in the PC's Shelf build. The Android app initiates the requests on
home Wi-Fi, using its paired TLS certificate pin and `Authorization: Bearer <per-device LAN token>` (or legacy
library-key token before re-pairing), as for `/lan/v1/hello`. Requests without valid authorization receive `401`
(`{"error":"device_revoked"}` after unpair). The app can long-poll while open and check the queue during its periodic
background work. Payloads, listings, and acknowledgements all transfer over LAN. Pending deliveries stay in the PC queue.

## List or wait

`GET /lan/v1/outbox?wait=N` returns `200` with `Content-Type: application/json`.
`N` is an integer number of seconds, clamped to 0–25 and defaulting to 0. The PC replies immediately if any item is
pending. When the queue is empty, up to two requests may wait until new items are queued or the timeout elapses.
Further polls reply immediately with the current list. Each LAN request has its own handler thread, including backup
plans and uploads.

```json
{
  "v": 1,
  "items": [
    {
      "id": "00000000000000000000000000000001",
      "kind": "file",
      "name": "photo.jpg",
      "size": 12345,
      "mime": "image/jpeg",
      "text": null,
      "created": 1780000000
    },
    {
      "id": "00000000000000000000000000000002",
      "kind": "text",
      "name": null,
      "size": 5,
      "mime": null,
      "text": "hello",
      "created": 1780000060
    }
  ]
}
```

The list contains up to 100 items, oldest first. An empty result is `{"v":1,"items":[]}`. IDs are 32 lowercase
hexadecimal characters. `created` is Unix time in whole seconds. Files have a sanitized original filename and a
best-effort MIME type, defaulting to `application/octet-stream`. For `text` and `link`, `text` is inline and `size`
counts UTF-8 bytes. Content over 64 KiB is a `file` named `message.txt` with MIME type `text/plain`.

## Download and acknowledge

- `GET /lan/v1/outbox/{id}` returns `200` with the body, `Content-Length`, `Content-Type`, and
  `Accept-Ranges: bytes`. Text and link bodies use `text/plain; charset=utf-8`.
- A single `Range: bytes=N-` returns `206` and `Content-Range: bytes N-(size-1)/size`, with `Content-Length` equal
  to the remaining bytes. Invalid or unsatisfiable ranges return `416` and `Content-Range: bytes */size`.
- Downloading an unknown, cancelled, delivered, or expired ID returns `404`.
- `POST /lan/v1/outbox/{id}/ack` returns `204` with an empty body. Send this after storing the file or handling the
  inline text. It removes the item and deletes the queued copy. Acknowledging an unknown ID also returns `204`.

## PC behavior

After the first authenticated LAN request, the Shelf shows **Your phone (Cloudwind)**. Any authenticated request
refreshes its 90-second online indicator. The PC remembers the phone across restarts and accepts sends while it is
offline. The existing LAN protocol does not provide a phone name.

Pending metadata and file copies live in `state/outbox/` beside `shelf.db`. Copying the bytes keeps a queued send
available after a Shelf temporary file expires or a source is moved. The queue survives PC agent restarts. Displayed
progress is session-local and counts bytes served, including the offset in a resumed download. The item remains
pending until acknowledged. Pending items expire seven days after queueing. Cancel from the dashboard to remove a
pending item and stop any further reads of its copy. Bytes already sent over the network may still reach the phone.
