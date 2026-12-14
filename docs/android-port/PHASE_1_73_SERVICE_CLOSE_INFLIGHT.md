# Phase 1.73 — service close during synchronous dispatch

A blocking endpoint holds a request in dispatch while another thread calls close(). The regression requires SessionBusy, confirms the session remains Open, releases the request, verifies its reply, and then closes successfully. Production already had the in-flight guard; this closes a missing regression gap. No HIPC/TIPC or service-specific behavior is introduced.
