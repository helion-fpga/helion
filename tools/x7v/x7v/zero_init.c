/* Power-up zero for x7v's Icarus RTL run (G80): an FPGA starts every flop
 * and RAM word at INIT, which is 0 unless the code gives a value. Icarus
 * starts them at X. At the end of time 0's active events put 0 into every
 * register and memory word that is still all X. */
#include <vpi_user.h>

static void zero_reg(vpiHandle r) {
    s_vpi_value v;
    /* Only a value that is still all X: Icarus applies declaration
     * initializers before this callback, and those must stand. */
    v.format = vpiBinStrVal;
    vpi_get_value(r, &v);
    for (const char *c = v.value.str; c && *c; c++)
        if (*c != 'x' && *c != 'X') return;
    v.format = vpiIntVal;
    v.value.integer = 0;
    vpi_put_value(r, &v, NULL, vpiNoDelay);
}

static void zero_scope(vpiHandle scope) {
    static const PLI_INT32 kinds[] = {vpiReg, vpiIntegerVar};
    for (unsigned k = 0; k < sizeof kinds / sizeof kinds[0]; k++) {
        vpiHandle it = vpi_iterate(kinds[k], scope), h;
        while (it && (h = vpi_scan(it))) zero_reg(h);
    }
    vpiHandle it = vpi_iterate(vpiMemory, scope), a;
    while (it && (a = vpi_scan(it))) {
        vpiHandle w = vpi_iterate(vpiMemoryWord, a), h;
        while (w && (h = vpi_scan(w))) zero_reg(h);
    }
    it = vpi_iterate(vpiInternalScope, scope);
    vpiHandle s;
    while (it && (s = vpi_scan(it))) {
        /* Task and function variables are not flops, and an automatic
         * one has no storage before a call: reading it crashes Icarus. */
        PLI_INT32 t = vpi_get(vpiType, s);
        if (t == vpiTask || t == vpiFunction || vpi_get(vpiAutomatic, s)) continue;
        zero_scope(s);
    }
}

static PLI_INT32 start(p_cb_data cb) {
    (void)cb;
    vpiHandle it = vpi_iterate(vpiModule, NULL), m;
    while (it && (m = vpi_scan(it))) zero_scope(m);
    return 0;
}

static void reg(void) {
    s_cb_data cb = {0};
    /* At the end of time 0's active events, not cbStartOfSimulation: a
     * value put before the network has settled never reaches the
     * continuous assigns that read the reg (Icarus 12: srl_fixed's
     * `assign q12 = a[11]` stayed X while `a` shifted, so most of its
     * outputs were never compared). Initial blocks have run by then, so
     * what they assign is no longer all X and stands. */
    static s_vpi_time t0 = {vpiSimTime, 0, 0, 0};
    cb.time = &t0;
    cb.reason = cbReadWriteSynch;
    cb.cb_rtn = start;
    vpi_register_cb(&cb);
}

void (*vlog_startup_routines[])(void) = {reg, 0};
