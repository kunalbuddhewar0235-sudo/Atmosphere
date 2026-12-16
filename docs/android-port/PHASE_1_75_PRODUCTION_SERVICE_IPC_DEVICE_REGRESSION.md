# Phase 1.75 — production executor service IPC device regression

## Coverage

Adds a separately named Android diagnostic that drives a controlled AArch64 guest program through the production guest process executor, scheduler, process-owned service-session table, SVC 0x22 request path, bounded endpoint dispatch, guest user-buffer reply copy-back, and SVC 0x0A thread exit.

The device workload performs 8 process cycles with 3 guest threads per cycle (24 guest thread executions and 24 synchronous service requests). It validates each thread's saved X0 result, reply bytes in guest memory, scheduler queue invariant, session close, thread retirement, and process stop/reset.

## JNI collision correction

The earlier experimental bridge reused the JNI export name already owned by the Phase 1.70 service IPC/TLS lifecycle diagnostic. This phase uses a distinct JNI method, preserving the Phase 1.70 check while making the new regression independently callable. Native report strings are JSON-escaped before serialization.

## Scope and limits

This exercises a bounded transport-neutral service endpoint through the production process executor. It is not a full Horizon HIPC/TIPC transport, domain-object implementation, descriptor translation layer, or commercial title test. Scheduler execution remains the current cooperative host-thread model; this does not claim parallel guest-thread execution.
