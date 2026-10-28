Yes. The peer that waits for connections (your "server") needs a persistent outbound connection to the rendezvous server, or has to poll it often. Its NAT drops any unsolicited inbound packet, so the rendezvous server can only reach it over a connection the server opened itself. That outbound connection is how it learns a client wants in.

The flow:

1. Registration. The server opens a long-lived TCP connection (or WebSocket) to the rendezvous server and keeps it alive. The rendezvous server sees its public IP:port, which is the NAT mapping, and records it under some ID.
2. Client request. The client connects to the rendezvous server and says "connect me to server X". The rendezvous server now knows both public endpoints.
3. Signaling. Over the existing connections, the rendezvous server tells each side the other's public endpoint and when to start: the server gets "client at A:p, punch now" and the client gets "server at B:q, punch now".
4. Simultaneous open. Both sides call connect() toward each other at about the same time.
   - Each side's outgoing SYN creates a NAT mapping that lets the other side's SYN in.
   - TCP simultaneous open, or one SYN arriving after the other side's mapping exists, completes the handshake.
   - After this, "client" and "server" are just two peers.

TCP-specific details:

- Reuse the local port. Set SO_REUSEADDR (plus SO_REUSEPORT on Unix) and bind the punch socket to the same local port as the rendezvous connection. That way the NAT is likely to reuse the public port the rendezvous server saw. Otherwise you're relying on port prediction.
- Timing. TCP is less forgiving than UDP. Some NATs answer an unsolicited SYN with a RST or an ICMP error, which kills that attempt. So retry connect() in a loop for a few seconds, and have the rendezvous server send "go" to both sides at once.
- Symmetric NATs mostly defeat it. These NATs pick a new public port for each destination, so the port the rendezvous server saw isn't the one used toward the peer. Carrier-grade NAT on mobile networks often behaves this way. Keep a relay fallback for this case.

Keeping the signaling channel alive:

- NATs expire idle TCP mappings. Common timeouts run from a few minutes to about 2 hours, and some middleboxes are more aggressive. Send an application-level ping every 3060 seconds or so.
- If a persistent connection costs too much, which is common on mobile, the alternatives are:
  - Push notifications (APNs/FCM) to wake the peer so it connects to the rendezvous server on demand.
  - Periodic polling, at the cost of connection latency.

Either way, the rule is the same: a peer behind NAT can only be reached through a path it opened itself. For hole punching, that path is the signaling channel to the rendezvous server.