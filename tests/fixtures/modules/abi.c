/* Exercise the public GNU 31 module header from a separately linked library. */
#include <emacs-module.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#ifndef NO_GPL_MARKER
int plugin_is_GPL_compatible;
#endif

#ifndef NO_INITIALIZER
static emacs_value saved;
static int finalized;

static emacs_value retain(emacs_env *e, emacs_value object) {
    emacs_value first = e->make_global_ref(e, object);
    emacs_value second = e->make_global_ref(e, object);
    e->free_global_ref(e, first);
    return second;
}

static emacs_value reference(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    if (saved) {
        emacs_value old = saved;
        /* Obtain a local reference before releasing the global one. */
        old = e->funcall(e, e->intern(e, "identity"), 1, &old);
        e->free_global_ref(e, saved);
        saved = n ? retain(e, args[0]) : NULL;
        return old;
    }
    if (n) saved = retain(e, args[0]);
    return e->intern(e, "nil");
}

static emacs_value add(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    intmax_t a = e->extract_integer(e, args[0]);
    intmax_t b = e->extract_integer(e, args[1]);
    if ((b > 0 && a > INTMAX_MAX - b) || (b < 0 && a < INTMAX_MIN - b)) {
        e->non_local_exit_signal(e, e->intern(e, "overflow-error"), e->intern(e, "nil"));
        return args[0];
    }
    return e->make_integer(e, a + b);
}

static emacs_value callback(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    return e->funcall(e, args[0], n-1, args+1);
}

static emacs_value capture(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    emacs_value value = e->funcall(e, args[0], 0, NULL);
    emacs_value kind, payload;
    int exit_kind = e->non_local_exit_get(e, &kind, &payload);
    if (exit_kind == emacs_funcall_exit_return) return value;
    e->non_local_exit_clear(e);
    emacs_value list[] = {e->make_integer(e, exit_kind), kind, payload};
    return e->funcall(e, e->intern(e, "list"), 3, list);
}

static emacs_value signal_or_throw(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    if (e->is_not_nil(e, args[0])) e->non_local_exit_throw(e, args[1], args[2]);
    else e->non_local_exit_signal(e, args[1], args[2]);
    return e->intern(e, "ignored");
}

static emacs_value roundtrip_string(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    ptrdiff_t size = 0;
    if (!e->copy_string_contents(e, args[0], NULL, &size)) return args[0];
    char *bytes = malloc(size);
    if (!bytes) abort();
    emacs_value result = args[0];
    if (e->copy_string_contents(e, args[0], bytes, &size))
        result = e->make_string(e, bytes, size-1);
    free(bytes);
    return result;
}

static emacs_value raw(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    return e->make_unibyte_string(e, "\0\xff", 2);
}

static emacs_value raw_symbol(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    return e->intern(e, "qa-\xc3\xa9");
}

static emacs_value buffer_size(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    char byte = 'X';
    ptrdiff_t size = 1;
    bool copied = e->copy_string_contents(e, args[0], &byte, &size);
    emacs_value symbol, payload;
    if (e->non_local_exit_get(e, &symbol, &payload) != emacs_funcall_exit_signal)
        return e->intern(e, "unexpected");
    e->non_local_exit_clear(e);
    emacs_value result[] = {e->intern(e, copied ? "t" : "nil"), symbol, payload,
        e->make_integer(e, size), e->make_integer(e, byte)};
    return e->funcall(e, e->intern(e, "list"), 5, result);
}

static emacs_value integer(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    int sign = 0;
    ptrdiff_t count = 0;
    if (!e->extract_big_integer(e, args[0], &sign, &count, NULL)) return args[0];
    emacs_limb_t *limbs = count ? calloc(count, sizeof *limbs) : NULL;
    if (count && !limbs) abort();
    emacs_value result = args[0];
    if (e->extract_big_integer(e, args[0], &sign, &count, limbs))
        result = e->make_big_integer(e, sign, count, limbs);
    free(limbs);
    return result;
}

static emacs_value timestamp(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    return e->make_time(e, e->extract_time(e, args[0]));
}

static void release(void *p) { finalized += *(int *)p; free(p); }

static emacs_value count(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    return e->make_integer(e, finalized);
}

static emacs_value own(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    int *p = malloc(sizeof *p);
    if (!p) abort();
    *p = (int)e->extract_integer(e, args[0]);
    if (e->non_local_exit_check(e)) { free(p); return args[0]; }
    if (n == 1) return e->make_user_ptr(e, release, p);
    emacs_value f = e->make_function(e, 0, 0, count, NULL, p);
    e->set_function_finalizer(e, f, release);
    return f;
}

static emacs_value objects(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    emacs_value ptr = e->vec_get(e, args[0], 0);
    int *p = e->get_user_ptr(e, ptr);
    if (e->non_local_exit_check(e)) return args[0];
    emacs_value v = e->make_float(e, e->extract_float(e, args[1]) + *p);
    e->vec_set(e, args[0], 1, v);
    emacs_value result[] = { e->type_of(e, ptr), e->vec_get(e, args[0], 1),
        e->make_integer(e, e->vec_size(e, args[0])), e->intern(e, e->eq(e, ptr, e->vec_get(e,args[0],0)) ? "yes":"no") };
    return e->funcall(e, e->intern(e, "list"), 4, result);
}

static emacs_value channel(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    int fd = e->open_channel(e, args[0]);
    if (fd < 0) return args[0];
    ssize_t sent = write(fd, "module\n", 7);
    close(fd);
    return e->make_integer(e, sent);
}

static emacs_value checks(emacs_env *e, ptrdiff_t n, emacs_value *args, void *data) {
    emacs_value ptr = args[0], fn = args[1];
    void *p = e->get_user_ptr(e, ptr);
    emacs_finalizer fin = e->get_user_finalizer(e, ptr);
    if (e->non_local_exit_check(e)) return ptr;
    e->set_user_finalizer(e, ptr, NULL);
    e->set_user_ptr(e, ptr, NULL);
    bool cleared = !e->get_user_finalizer(e, ptr) && !e->get_user_ptr(e, ptr);
    e->set_user_ptr(e, ptr, p);
    e->set_user_finalizer(e, ptr, fin);
    emacs_value result[] = {e->intern(e, cleared && fin == release ? "t" : "nil"),
        e->intern(e, e->get_function_finalizer(e, fn) == release ? "t" : "nil"),
        e->make_integer(e, e->should_quit(e)), e->make_integer(e, e->process_input(e))};
    return e->funcall(e, e->intern(e, "list"), 4, result);
}

static void bind(emacs_env *e, const char *name, int min, int max, emacs_function fn) {
    emacs_value function = e->make_function(e, min, max, fn, "Module documentation.", NULL);
    if (fn == add) e->make_interactive(e, function, e->make_string(e, "p\np", 3));
    emacs_value args[] = {e->intern(e, name), function};
    e->funcall(e, e->intern(e, "defalias"), 2, args);
}

int emacs_module_init(struct emacs_runtime *runtime) {
    if (runtime->size < sizeof *runtime) return 1;
    emacs_env *e = runtime->get_environment(runtime);
    if (e->size < sizeof *e) return 2;
#ifdef INIT_STATUS
    e->non_local_exit_signal(e, e->intern(e, "arith-error"), e->intern(e, "nil"));
    return INIT_STATUS;
#elif defined(INIT_SIGNAL)
    bind(e, "qa-module-before-error", 2, 2, add);
    e->non_local_exit_signal(e, e->intern(e, "arith-error"), e->intern(e, "nil"));
    return 0;
#elif defined(CHECK_GLOBAL_KIND)
    /* The local handle remains live. Only handles returned by
       make_global_ref can be passed to free_global_ref in assertion mode. */
    emacs_value local = e->intern(e, "qa-reference-category");
    e->make_global_ref(e, local);
    e->make_global_ref(e, local);
    fputs("checking global references", stdout);
    e->free_global_ref(e, local);
    return 0;
#elif defined(ALTERNATE)
    bind(e, "qa-module-alt", 2, 2, add);
    emacs_value feature = e->intern(e, "qa.native.alt");
    e->funcall(e, e->intern(e, "provide"), 1, &feature);
    return 0;
#else
    bind(e, "qa-module-add", 2, 2, add);
    bind(e, "qa-module-callback", 1, emacs_variadic_function, callback);
    bind(e, "qa-module-capture", 1, 1, capture);
    bind(e, "qa-module-exit", 3, 3, signal_or_throw);
    bind(e, "qa-module-string", 1, 1, roundtrip_string);
    bind(e, "qa-module-buffer-size", 1, 1, buffer_size);
    bind(e, "qa-module-raw", 0, 0, raw);
    bind(e, "qa-module-raw-symbol", 0, 0, raw_symbol);
    bind(e, "qa-module-integer", 1, 1, integer);
    bind(e, "qa-module-time", 1, 1, timestamp);
    bind(e, "qa-module-ref", 0, 1, reference);
    bind(e, "qa-module-own", 1, 2, own);
    bind(e, "qa-module-finalized", 0, 0, count);
    bind(e, "qa-module-objects", 2, 2, objects);
    bind(e, "qa-module-channel", 1, 1, channel);
    bind(e, "qa-module-checks", 2, 2, checks);
    emacs_value load_file = e->intern(e, "load-file-name");
    emacs_value record[] = {e->intern(e, "qa-module-loaded-from"),
        e->funcall(e, e->intern(e, "symbol-value"), 1, &load_file)};
    e->funcall(e, e->intern(e, "set"), 2, record);
    emacs_value feature = e->intern(e, "qa-native");
    e->funcall(e, e->intern(e, "provide"), 1, &feature);
    return 0;
#endif
}
#endif
