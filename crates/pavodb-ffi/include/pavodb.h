#ifndef PAVODB_V1_H
#define PAVODB_V1_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define PAVODB_V1_OK 0u
#define PAVODB_V1_ERROR 1u
#define PAVODB_V1_INTERNAL 2u
#define PAVODB_V1_MEMORY 0u
#define PAVODB_V1_READ_ONLY 1u
#define PAVODB_V1_READ_WRITE 2u     /* open or create */
#define PAVODB_V1_CREATE_NEW 3u     /* never overwrite an existing path */
#define PAVODB_V1_OPEN_EXISTING 4u  /* never create; legacy v1 stays read-only */

typedef uint64_t pavodb_v1_handle;
typedef struct pavodb_v1_reply {
    uint32_t status;
    uint32_t reserved; /* zero */
    pavodb_v1_handle handle;
} pavodb_v1_reply;

/* ABI version is 1. All strings are pointer + UTF-8 byte count, excluding
 * any C terminator. NULL is valid only with count zero. Input strings must
 * be readable and immutable until the function returns.
 *
 * On OK: open/session/prepare yield a database/session/plan, query/run yield
 * a JSON document, transaction operations and cancel yield zero.
 * On ERROR: handle holds JSON {"stage":...,"error":...}.
 * On INTERNAL: handle is zero. Do not retry a write with unknown outcome.
 * Release EVERY nonzero handle exactly once using pavodb_v1_release().
 * Do not race release against use. Calls sharing one session do not queue.
 */
uint32_t pavodb_v1_version(void);
pavodb_v1_reply pavodb_v1_open(const char *path, size_t path_len, uint32_t mode);
pavodb_v1_reply pavodb_v1_session(pavodb_v1_handle database);
pavodb_v1_reply pavodb_v1_begin(pavodb_v1_handle session, uint32_t read_only);
pavodb_v1_reply pavodb_v1_commit(pavodb_v1_handle session);
pavodb_v1_reply pavodb_v1_rollback(pavodb_v1_handle session);

/* One Cypher statement per query or prepare, with an optional trailing ';'.
 * Extra statements fail before any execution. Run sequentially in one explicit
 * transaction for atomic scripts. A failed prepare does not abort it.
 * Writes require begin(session,0). Errors from query/run in an explicit
 * transaction discard private writes and release the writer once the call
 * has acquired the session. The host must still roll back that session.
 * Empty params means {}. All JSON objects, including nested parameters,
 * must have unique keys after escape decoding. Output is a JSON
 * object with columns and rows. Plans bind anew for each run. */
pavodb_v1_reply pavodb_v1_prepare(pavodb_v1_handle session, const char *query, size_t query_len);
pavodb_v1_reply pavodb_v1_query(pavodb_v1_handle session, const char *query, size_t query_len,
                                const char *params, size_t params_len);
pavodb_v1_reply pavodb_v1_run(pavodb_v1_handle session, pavodb_v1_handle plan,
                              const char *params, size_t params_len);
/* Cooperative, thread-safe interruption of current execution, not commit. */
pavodb_v1_reply pavodb_v1_cancel(pavodb_v1_handle session);

/* Returns required byte count INCLUDING the trailing NUL. A missing, stale,
 * or non-JSON handle yields 0. No bytes written if NULL or too small.
 * Otherwise dst must be writable for capacity bytes. */
size_t pavodb_v1_copy_json(pavodb_v1_handle document, char *dst, size_t capacity);
/* Returns OK, ERROR for an invalid handle, or INTERNAL on panic. */
uint32_t pavodb_v1_release(pavodb_v1_handle handle);

#ifdef __cplusplus
}
#endif
#endif
