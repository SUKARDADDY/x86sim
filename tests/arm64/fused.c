// Are multiply-adds rounded once, as Arm's are? fmadd / fmla (scalar, vector, 32 and 64 bits), frecps and frsqrts on
// operands where a multiply and an add give another last bit, and how long a loop of them takes. On a host without AVX
// and FMA libarm64jit translates them as a multiply and an add unless X86SIM_A64_EXACT_FMA=1 (jit.cpp unfused_fma):
// "unfused" there, "fused" everywhere else and on the Mac.
#include <arm_neon.h>
#include <mach/mach_time.h>
#include <math.h>
#include <stdio.h>

static int bad;
static void check(const char *what, int fused) { printf("%-12s %s\n", what, fused ? "fused" : "unfused"); bad += !fused; }

int main(void) {
    // (1 + e)(1 - e) - 1 = -e*e: 0 when the product is rounded first
    volatile float e = 0x1p-13f, one = 1, minus = -1;
    volatile double de = 0x1p-30, done = 1, dminus = -1;
    const float p = one + e, m = one - e;
    const double dp = done + de, dm = done - de;
    float s, r;
    double d;
    __asm__("fmadd %s0, %s1, %s2, %s3" : "=w"(s) : "w"(p), "w"(m), "w"(minus));
    check("fmadd s", s == -0x1p-26f);
    __asm__("fmadd %d0, %d1, %d2, %d3" : "=w"(d) : "w"(dp), "w"(dm), "w"(dminus));
    check("fmadd d", d == -0x1p-60);
    check("fmla 4s", vgetq_lane_f32(vfmaq_f32(vdupq_n_f32(minus), vdupq_n_f32(p), vdupq_n_f32(m)), 3) == -0x1p-26f);
    check("fmla 2d", vgetq_lane_f64(vfmaq_f64(vdupq_n_f64(dminus), vdupq_n_f64(dp), vdupq_n_f64(dm)), 1) == -0x1p-60);
    const float p2 = 2 * p, p3 = 3 * p;
    __asm__("frecps %s0, %s1, %s2" : "=w"(r) : "w"(p2), "w"(m));
    check("frecps s", r == 0x1p-25f);
    __asm__("frsqrts %s0, %s1, %s2" : "=w"(r) : "w"(p3), "w"(m));
    check("frsqrts s", r == 0x1.8p-26f);

    float32x4_t a = vdupq_n_f32(0.5f), k = vdupq_n_f32(0.25f), c = vdupq_n_f32(0.3f);
    const uint64_t t0 = mach_absolute_time();
    for (int i = 0; i < 4000000; i++) a = vfmaq_f32(c, a, k);
    const uint64_t t1 = mach_absolute_time();
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    printf("4 M fmla: %.1f ms (%a)\n", (double)(t1 - t0) * tb.numer / tb.denom / 1e6, vgetq_lane_f32(a, 0));
    return bad != 0;
}
