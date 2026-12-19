#ifdef NDEBUG
#error "Assertions are required for the C ABI smoke test"
#endif
#include "pavodb.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

_Static_assert(sizeof(pavodb_v1_reply) == 16, "unexpected v1 reply layout");
_Static_assert(offsetof(pavodb_v1_reply, handle) == 8, "unexpected v1 handle offset");

static pavodb_v1_handle ok(pavodb_v1_reply r) {
    assert(r.status == PAVODB_V1_OK && r.reserved == 0);
    return r.handle;
}

static void drop_handle(pavodb_v1_handle h) {
    uint32_t rc = pavodb_v1_release(h);
    assert(rc == PAVODB_V1_OK);
}

int main(void) {
    assert(pavodb_v1_version() == 1);
    pavodb_v1_handle db = ok(pavodb_v1_open(NULL, 0, PAVODB_V1_MEMORY));
    pavodb_v1_handle s = ok(pavodb_v1_session(db));
    drop_handle(db);  /* the session keeps its own reference */
    const char q[] = "RETURN $n AS n";
    const char params[] = "{\"n\":9223372036854775807}";
    pavodb_v1_handle plan = ok(pavodb_v1_prepare(s, q, sizeof q - 1));
    pavodb_v1_handle result = ok(pavodb_v1_run(s, plan, params, strlen(params)));
    drop_handle(plan);
    drop_handle(s);
    size_t n = pavodb_v1_copy_json(result, NULL, 0);
    assert(n > 1);
    char *buf = malloc(n);
    if (!buf) {
        drop_handle(result);
        return 1;
    }
    memset(buf, '#', n);
    assert(pavodb_v1_copy_json(result, buf, n - 1) == n && buf[0] == '#');
    assert(pavodb_v1_copy_json(result, buf, n) == n && buf[n - 1] == '\0');
    assert(strstr(buf, "9223372036854775807"));
    puts(buf);
    free(buf);
    drop_handle(result);
    assert(!pavodb_v1_copy_json(result, NULL, 0));
    assert(pavodb_v1_release(result) == PAVODB_V1_ERROR);
    return 0;
}
