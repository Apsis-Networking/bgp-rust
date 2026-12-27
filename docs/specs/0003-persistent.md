# 0003 Persistent IPv4 lab peering

Keep listening across announcements, withdrawals and disconnects. Permit
multiple explicitly configured peers and one import prefix. Select the
shortest accepted AS path with a stable peer address tie break. Remove
disconnected routes and restore the next best path. Support a bounded
runtime for experiments and optional installation into a dedicated Linux
table. Never overwrite an existing route on initial installation. Withdraw
owned routes on shutdown. Test competing candidates, repeated connections,
kernel command construction and cleanup. Full Internet policy, capabilities,
four-byte ASNs and changes to the main table remain out of scope.
