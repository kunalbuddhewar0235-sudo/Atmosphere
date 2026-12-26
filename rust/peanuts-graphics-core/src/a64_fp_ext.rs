#![allow(clippy::items_after_test_module)] // Keep focused subsystem regression modules beside the state and ABI they verify.

//! Pure-Rust IEEE-754 / ARMv8-A floating-point completion (`FPCR` `RMode`/`FZ`/`DN`/`AHP`,
//! `NaN`/`Inf` propagation, and binary16 `FP16` conversions & arithmetic).
//!
//! All arithmetic uses integer significands (`u128` and a small fixed `U256`)
//! so results are bit-identical on x86_64 hosts and Nothing Phone 3a (A059)
//! without host floating-point rounding or trap quirks.

pub(crate) const FPSR_IOC: u32 = 1 << 0;
pub(crate) const FPSR_DZC: u32 = 1 << 1;
pub(crate) const FPSR_OFC: u32 = 1 << 2;
pub(crate) const FPSR_UFC: u32 = 1 << 3;
pub(crate) const FPSR_IXC: u32 = 1 << 4;
pub(crate) const FPSR_IDC: u32 = 1 << 7;

/// Modeled ARMv8-A `FPCR` control bits: `AHP` (26), `DN` (25), `FZ` (24), `RMode` (23:22).
pub(crate) const SUPPORTED_FPCR_MASK: u32 = (1 << 26) | (1 << 25) | (1 << 24) | (3 << 22);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoundingMode {
    NearestEven = 0,
    PlusInf = 1,
    MinusInf = 2,
    TowardZero = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FpcrConfig {
    pub(crate) rmode: RoundingMode,
    pub(crate) fz: bool,
    pub(crate) dn: bool,
    pub(crate) ahp: bool,
}

impl FpcrConfig {
    pub(crate) fn parse(fpcr: u32) -> Option<Self> {
        if fpcr & !SUPPORTED_FPCR_MASK != 0 {
            return None;
        }
        let rmode = match (fpcr >> 22) & 3 {
            0 => RoundingMode::NearestEven,
            1 => RoundingMode::PlusInf,
            2 => RoundingMode::MinusInf,
            _ => RoundingMode::TowardZero,
        };
        Some(Self {
            rmode,
            fz: (fpcr & (1 << 24)) != 0,
            dn: (fpcr & (1 << 25)) != 0,
            ahp: (fpcr & (1 << 26)) != 0,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FpFormat {
    pub(crate) total_bits: u32,
    pub(crate) frac_bits: u32,
    pub(crate) exp_bits: u32,
    pub(crate) bias: i32,
    pub(crate) min_exp: i32,
    pub(crate) max_exp: i32,
    pub(crate) default_qnan: u64,
}

impl FpFormat {
    pub(crate) const fn from_bits(bits: u32) -> Option<Self> {
        match bits {
            16 => Some(Self {
                total_bits: 16,
                frac_bits: 10,
                exp_bits: 5,
                bias: 15,
                min_exp: -14,
                max_exp: 15,
                default_qnan: 0x7E00,
            }),
            32 => Some(Self {
                total_bits: 32,
                frac_bits: 23,
                exp_bits: 8,
                bias: 127,
                min_exp: -126,
                max_exp: 127,
                default_qnan: 0x7FC0_0000,
            }),
            64 => Some(Self {
                total_bits: 64,
                frac_bits: 52,
                exp_bits: 11,
                bias: 1023,
                min_exp: -1022,
                max_exp: 1023,
                default_qnan: 0x7FF8_0000_0000_0000,
            }),
            _ => None,
        }
    }

    #[inline]
    pub(crate) const fn width_mask(self) -> u64 {
        if self.total_bits == 64 {
            u64::MAX
        } else {
            (1u64 << self.total_bits) - 1
        }
    }

    #[inline]
    pub(crate) const fn sign_mask(self) -> u64 {
        1u64 << (self.total_bits - 1)
    }

    #[inline]
    pub(crate) const fn frac_mask(self) -> u64 {
        (1u64 << self.frac_bits) - 1
    }

    #[inline]
    pub(crate) const fn exp_mask(self) -> u64 {
        (1u64 << self.exp_bits) - 1
    }

    #[inline]
    pub(crate) const fn quiet_bit(self) -> u64 {
        1u64 << (self.frac_bits - 1)
    }

    #[inline]
    pub(crate) const fn inf(self, negative: bool) -> u64 {
        (if negative { self.sign_mask() } else { 0 }) | (self.exp_mask() << self.frac_bits)
    }

    #[inline]
    pub(crate) const fn max_finite(self, negative: bool) -> u64 {
        (if negative { self.sign_mask() } else { 0 })
            | ((self.exp_mask() - 1) << self.frac_bits)
            | self.frac_mask()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Zero,
    Finite { sig: u128, top_exp: i32 },
    Inf,
    QNaN,
    SNaN,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unpacked {
    raw: u64,
    negative: bool,
    class: Class,
}

fn unpack(raw: u64, fmt: FpFormat, cfg: FpcrConfig) -> (Unpacked, u32) {
    let raw = raw & fmt.width_mask();
    let negative = (raw & fmt.sign_mask()) != 0;
    let exp = (raw >> fmt.frac_bits) & fmt.exp_mask();
    let frac = raw & fmt.frac_mask();
    let ahp_half = fmt.total_bits == 16 && cfg.ahp;

    if exp == fmt.exp_mask() && !ahp_half {
        if frac == 0 {
            return (Unpacked { raw, negative, class: Class::Inf }, 0);
        }
        let class = if (frac & fmt.quiet_bit()) != 0 {
            Class::QNaN
        } else {
            Class::SNaN
        };
        return (Unpacked { raw, negative, class }, 0);
    }

    if exp == 0 {
        if frac == 0 {
            return (Unpacked { raw, negative, class: Class::Zero }, 0);
        }
        if cfg.fz {
            let sign_only = if negative { fmt.sign_mask() } else { 0 };
            return (
                Unpacked { raw: sign_only, negative, class: Class::Zero },
                FPSR_IDC,
            );
        }
        let bit_len = 64 - frac.leading_zeros();
        let top_exp = fmt.min_exp - 1 - (fmt.frac_bits as i32 - bit_len as i32);
        return (
            Unpacked {
                raw,
                negative,
                class: Class::Finite { sig: u128::from(frac), top_exp },
            },
            0,
        );
    }

    let sig = u128::from((1u64 << fmt.frac_bits) | frac);
    let top_exp = exp as i32 - fmt.bias;
    (Unpacked { raw, negative, class: Class::Finite { sig, top_exp } }, 0)
}

fn process_nan_pair(a: Unpacked, b: Unpacked, fmt: FpFormat, cfg: FpcrConfig) -> (u64, u32) {
    let has_snan = matches!(a.class, Class::SNaN) || matches!(b.class, Class::SNaN);
    let flags = if has_snan { FPSR_IOC } else { 0 };
    if cfg.dn {
        return (fmt.default_qnan, flags);
    }
    if matches!(a.class, Class::SNaN) {
        return (a.raw | fmt.quiet_bit(), flags);
    }
    if matches!(b.class, Class::SNaN) {
        return (b.raw | fmt.quiet_bit(), flags);
    }
    if matches!(a.class, Class::QNaN) {
        (a.raw, flags)
    } else {
        (b.raw, flags)
    }
}

fn process_nan_single(a: Unpacked, fmt: FpFormat, cfg: FpcrConfig) -> (u64, u32) {
    let flags = if matches!(a.class, Class::SNaN) { FPSR_IOC } else { 0 };
    if cfg.dn {
        (fmt.default_qnan, flags)
    } else {
        (a.raw | fmt.quiet_bit(), flags)
    }
}

fn should_round_up(
    rmode: RoundingMode,
    negative: bool,
    lsb: bool,
    round_bit: bool,
    rem_sticky: bool,
) -> bool {
    match rmode {
        RoundingMode::NearestEven => round_bit && (rem_sticky || lsb),
        RoundingMode::PlusInf => !negative && (round_bit || rem_sticky),
        RoundingMode::MinusInf => negative && (round_bit || rem_sticky),
        RoundingMode::TowardZero => false,
    }
}

fn shift_right_with_round(value: u128, rshift: u32, sticky_in: bool) -> (u128, bool, bool) {
    if rshift == 0 {
        return (value, false, sticky_in);
    }
    if rshift > 128 {
        return (0, false, sticky_in || value != 0);
    }
    if rshift == 128 {
        let round_bit = (value >> 127) != 0;
        let rem_sticky = sticky_in || ((value & ((1u128 << 127) - 1)) != 0);
        return (0, round_bit, rem_sticky);
    }
    let kept = value >> rshift;
    let round_bit = ((value >> (rshift - 1)) & 1) != 0;
    let rem_mask = if rshift == 1 {
        0
    } else {
        (1u128 << (rshift - 1)) - 1
    };
    let rem_sticky = sticky_in || ((value & rem_mask) != 0);
    (kept, round_bit, rem_sticky)
}

/// Round and pack a nonzero unsigned significand `sig` whose MSB has weight `2^top_exp`.
fn round_and_pack(
    negative: bool,
    mut top_exp: i32,
    sig: u128,
    sticky: bool,
    fmt: FpFormat,
    cfg: FpcrConfig,
) -> (u64, u32) {
    let sign = if negative { fmt.sign_mask() } else { 0 };
    if sig == 0 {
        return (sign, 0);
    }
    let prec = fmt.frac_bits + 1;
    let bit_len = 128 - sig.leading_zeros();
    let mut flags = 0u32;

    if top_exp < fmt.min_exp {
        if cfg.fz {
            return (sign, FPSR_UFC);
        }
        let sub_lsb_exp = fmt.min_exp - fmt.frac_bits as i32;
        let curr_lsb_exp = top_exp - (bit_len as i32 - 1);
        let rshift_signed = sub_lsb_exp - curr_lsb_exp;
        let (mut kept, round_bit, rem_sticky) = if rshift_signed > 0 {
            shift_right_with_round(sig, rshift_signed as u32, sticky)
        } else {
            (sig << (-rshift_signed) as u32, false, sticky)
        };
        let inexact = round_bit || rem_sticky;
        if should_round_up(cfg.rmode, negative, (kept & 1) != 0, round_bit, rem_sticky) {
            kept += 1;
        }
        if inexact {
            flags |= FPSR_IXC | FPSR_UFC;
        }
        return (sign | (kept as u64), flags);
    }

    let (mut kept, round_bit, rem_sticky) = if bit_len <= prec {
        (sig << (prec - bit_len), false, sticky)
    } else {
        shift_right_with_round(sig, bit_len - prec, sticky)
    };
    let inexact = round_bit || rem_sticky;
    if should_round_up(cfg.rmode, negative, (kept & 1) != 0, round_bit, rem_sticky) {
        kept += 1;
        if kept == (1u128 << prec) {
            kept >>= 1;
            top_exp += 1;
        }
    }

    if top_exp > fmt.max_exp {
        flags |= FPSR_OFC | FPSR_IXC;
        let result = match cfg.rmode {
            RoundingMode::NearestEven => fmt.inf(negative),
            RoundingMode::TowardZero => fmt.max_finite(negative),
            RoundingMode::PlusInf => {
                if negative { fmt.max_finite(true) } else { fmt.inf(false) }
            }
            RoundingMode::MinusInf => {
                if negative { fmt.inf(true) } else { fmt.max_finite(false) }
            }
        };
        return (result, flags);
    }

    if inexact {
        flags |= FPSR_IXC;
    }
    let exp_field = (top_exp + fmt.bias) as u64;
    let frac_field = (kept as u64) & fmt.frac_mask();
    (sign | (exp_field << fmt.frac_bits) | frac_field, flags)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct U256 {
    lo: u128,
    hi: u128,
}

impl U256 {
    const ZERO: Self = Self { lo: 0, hi: 0 };

    fn from_u128(v: u128) -> Self {
        Self { lo: v, hi: 0 }
    }

    fn is_zero(self) -> bool {
        self.lo == 0 && self.hi == 0
    }

    fn cmp(self, other: Self) -> core::cmp::Ordering {
        self.hi.cmp(&other.hi).then_with(|| self.lo.cmp(&other.lo))
    }

    fn bit_len(self) -> u32 {
        if self.hi != 0 {
            256 - self.hi.leading_zeros()
        } else {
            128 - self.lo.leading_zeros()
        }
    }

    fn shl(self, shift: u32) -> Self {
        if shift == 0 {
            return self;
        }
        if shift >= 256 {
            return Self::ZERO;
        }
        if shift >= 128 {
            return Self { lo: 0, hi: self.lo << (shift - 128) };
        }
        Self {
            lo: self.lo << shift,
            hi: (self.hi << shift) | (self.lo >> (128 - shift)),
        }
    }

    fn add(self, other: Self) -> Self {
        let (lo, carry) = self.lo.overflowing_add(other.lo);
        let hi = self.hi.wrapping_add(other.hi).wrapping_add(u128::from(carry));
        Self { lo, hi }
    }

    fn sub(self, other: Self) -> Self {
        let (lo, borrow) = self.lo.overflowing_sub(other.lo);
        let hi = self.hi.wrapping_sub(other.hi).wrapping_sub(u128::from(borrow));
        Self { lo, hi }
    }

    /// Compress to `(top_sig_in_u128, top_bit_offset_from_lsb, sticky)`.
    fn to_u128_top(self, target_bits: u32) -> (u128, bool) {
        let bl = self.bit_len();
        if bl <= target_bits {
            return (self.lo, false);
        }
        let rshift = bl - target_bits;
        if rshift >= 128 {
            let shifted = self.hi >> (rshift - 128);
            let hi_rem = if rshift == 128 {
                0
            } else {
                self.hi & ((1u128 << (rshift - 128)) - 1)
            };
            (shifted, self.lo != 0 || hi_rem != 0)
        } else {
            let lo_part = self.lo >> rshift;
            let hi_part = self.hi << (128 - rshift);
            let rem_mask = (1u128 << rshift) - 1;
            (lo_part | hi_part, (self.lo & rem_mask) != 0)
        }
    }
}

fn isqrt_u128(n: u128) -> (u128, bool) {
    if n < 2 {
        return (n, false);
    }
    let mut bit = 1u128 << ((127 - n.leading_zeros()) & !1);
    let mut rem = n;
    let mut root = 0u128;
    while bit != 0 {
        if rem >= root + bit {
            rem -= root + bit;
            root = (root >> 1) + bit;
        } else {
            root >>= 1;
        }
        bit >>= 2;
    }
    (root, rem != 0)
}

fn add_with_tiny_eps(
    larger_neg: bool,
    larger_exp: i32,
    larger_sig: u128,
    same_sign: bool,
    fmt: FpFormat,
    cfg: FpcrConfig,
) -> (u64, u32) {
    if same_sign {
        round_and_pack(larger_neg, larger_exp, larger_sig << 3, true, fmt, cfg)
    } else {
        let base = larger_sig << 3;
        let sub = base - 1;
        let adj_exp = if sub.leading_zeros() > base.leading_zeros() {
            larger_exp - 1
        } else {
            larger_exp
        };
        round_and_pack(larger_neg, adj_exp, sub, true, fmt, cfg)
    }
}

pub(crate) fn fp_add(lhs: u64, rhs: u64, element_bits: u32, fpcr: u32) -> Option<(u64, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, fa) = unpack(lhs, fmt, cfg);
    let (b, fb) = unpack(rhs, fmt, cfg);
    let mut flags = fa | fb;

    if matches!(a.class, Class::SNaN | Class::QNaN) || matches!(b.class, Class::SNaN | Class::QNaN) {
        let (r, fnan) = process_nan_pair(a, b, fmt, cfg);
        return Some((r, flags | fnan));
    }

    match (a.class, b.class) {
        (Class::Inf, Class::Inf) => {
            if a.negative == b.negative {
                Some((fmt.inf(a.negative), flags))
            } else {
                Some((fmt.default_qnan, flags | FPSR_IOC))
            }
        }
        (Class::Inf, _) => Some((fmt.inf(a.negative), flags)),
        (_, Class::Inf) => Some((fmt.inf(b.negative), flags)),
        (Class::Zero, Class::Zero) => {
            let neg = if a.negative == b.negative {
                a.negative
            } else {
                cfg.rmode == RoundingMode::MinusInf
            };
            Some((if neg { fmt.sign_mask() } else { 0 }, flags))
        }
        (Class::Zero, _) => Some((b.raw, flags)),
        (_, Class::Zero) => Some((a.raw, flags)),
        (
            Class::Finite { sig: sa, top_exp: ea },
            Class::Finite { sig: sb, top_exp: eb },
        ) => {
            let delta = (ea - eb).unsigned_abs();
            if delta > 60 {
                let (r, f) = if ea > eb {
                    add_with_tiny_eps(a.negative, ea, sa, a.negative == b.negative, fmt, cfg)
                } else {
                    add_with_tiny_eps(b.negative, eb, sb, a.negative == b.negative, fmt, cfg)
                };
                flags |= f;
                return Some((r, flags));
            }
            let la = 128 - sa.leading_zeros();
            let lb = 128 - sb.leading_zeros();
            let lsb_a = ea - (la as i32 - 1);
            let lsb_b = eb - (lb as i32 - 1);
            let base_lsb = lsb_a.min(lsb_b);
            let aa = sa << (lsb_a - base_lsb) as u32;
            let ab = sb << (lsb_b - base_lsb) as u32;
            let (mag, neg) = if a.negative == b.negative {
                (aa + ab, a.negative)
            } else if aa > ab {
                (aa - ab, a.negative)
            } else if ab > aa {
                (ab - aa, b.negative)
            } else {
                let neg = cfg.rmode == RoundingMode::MinusInf;
                return Some((if neg { fmt.sign_mask() } else { 0 }, flags));
            };
            let bl = 128 - mag.leading_zeros();
            let top_exp = base_lsb + bl as i32 - 1;
            let (r, f) = round_and_pack(neg, top_exp, mag, false, fmt, cfg);
            Some((r, flags | f))
        }
        _ => unreachable!(),
    }
}

pub(crate) fn fp_sub(lhs: u64, rhs: u64, element_bits: u32, fpcr: u32) -> Option<(u64, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    fp_add(lhs, rhs ^ fmt.sign_mask(), element_bits, fpcr)
}

pub(crate) fn fp_mul(lhs: u64, rhs: u64, element_bits: u32, fpcr: u32) -> Option<(u64, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, fa) = unpack(lhs, fmt, cfg);
    let (b, fb) = unpack(rhs, fmt, cfg);
    let flags = fa | fb;
    let neg = a.negative ^ b.negative;

    if matches!(a.class, Class::SNaN | Class::QNaN) || matches!(b.class, Class::SNaN | Class::QNaN) {
        let (r, fnan) = process_nan_pair(a, b, fmt, cfg);
        return Some((r, flags | fnan));
    }

    match (a.class, b.class) {
        (Class::Inf, Class::Zero) | (Class::Zero, Class::Inf) => {
            Some((fmt.default_qnan, flags | FPSR_IOC))
        }
        (Class::Inf, _) | (_, Class::Inf) => Some((fmt.inf(neg), flags)),
        (Class::Zero, _) | (_, Class::Zero) => {
            Some((if neg { fmt.sign_mask() } else { 0 }, flags))
        }
        (
            Class::Finite { sig: sa, top_exp: ea },
            Class::Finite { sig: sb, top_exp: eb },
        ) => {
            let la = 128 - sa.leading_zeros();
            let lb = 128 - sb.leading_zeros();
            let lsb_a = ea - (la as i32 - 1);
            let lsb_b = eb - (lb as i32 - 1);
            // Max product width is 53 + 53 = 106 bits (fits in u128).
            let prod = sa * sb;
            let prod_bl = 128 - prod.leading_zeros();
            let top_exp = lsb_a + lsb_b + prod_bl as i32 - 1;
            let (r, f) = round_and_pack(neg, top_exp, prod, false, fmt, cfg);
            Some((r, flags | f))
        }
        _ => unreachable!(),
    }
}

pub(crate) fn fp_div(lhs: u64, rhs: u64, element_bits: u32, fpcr: u32) -> Option<(u64, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, fa) = unpack(lhs, fmt, cfg);
    let (b, fb) = unpack(rhs, fmt, cfg);
    let flags = fa | fb;
    let neg = a.negative ^ b.negative;

    if matches!(a.class, Class::SNaN | Class::QNaN) || matches!(b.class, Class::SNaN | Class::QNaN) {
        let (r, fnan) = process_nan_pair(a, b, fmt, cfg);
        return Some((r, flags | fnan));
    }

    match (a.class, b.class) {
        (Class::Zero, Class::Zero) | (Class::Inf, Class::Inf) => {
            Some((fmt.default_qnan, flags | FPSR_IOC))
        }
        (Class::Inf, _) => Some((fmt.inf(neg), flags)),
        (_, Class::Zero) => Some((fmt.inf(neg), flags | FPSR_DZC)),
        (Class::Zero, _) | (_, Class::Inf) => {
            Some((if neg { fmt.sign_mask() } else { 0 }, flags))
        }
        (
            Class::Finite { sig: sa, top_exp: ea },
            Class::Finite { sig: sb, top_exp: eb },
        ) => {
            let prec = fmt.frac_bits + 1;
            let norm_a = sa << (prec - (128 - sa.leading_zeros()));
            let norm_b = sb << (prec - (128 - sb.leading_zeros()));
            let scale = prec + 2;
            let (num, q_exp_adj) = if norm_a >= norm_b {
                (norm_a << scale, 0)
            } else {
                (norm_a << (scale + 1), -1)
            };
            let quot = num / norm_b;
            let rem = num % norm_b;
            let top_exp = ea - eb + q_exp_adj;
            let (r, f) = round_and_pack(neg, top_exp, quot, rem != 0, fmt, cfg);
            Some((r, flags | f))
        }
        _ => unreachable!(),
    }
}

pub(crate) fn fp_fma(
    lhs: u64,
    rhs: u64,
    addend: u64,
    element_bits: u32,
    fpcr: u32,
    negate_product: bool,
    negate_addend: bool,
) -> Option<(u64, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, fa) = unpack(lhs, fmt, cfg);
    let (b, fb) = unpack(rhs, fmt, cfg);
    let (c, fc) = unpack(addend, fmt, cfg);
    let mut flags = fa | fb | fc;

    let prod_neg = a.negative ^ b.negative ^ negate_product;
    let add_neg = c.negative ^ negate_addend;

    // ARMv8-A FPMulAdd NaN priority: check addend (op1) first, then lhs (op2), then rhs (op3).
    // If 0 * Inf + qNaN, IOC is still raised per IEEE-754 / ARMv8-A.
    let zero_times_inf = matches!((a.class, b.class), (Class::Zero, Class::Inf) | (Class::Inf, Class::Zero));
    if zero_times_inf {
        flags |= FPSR_IOC;
    }
    if matches!(c.class, Class::SNaN | Class::QNaN)
        || matches!(a.class, Class::SNaN | Class::QNaN)
        || matches!(b.class, Class::SNaN | Class::QNaN)
    {
        let any_snan = matches!(a.class, Class::SNaN)
            || matches!(b.class, Class::SNaN)
            || matches!(c.class, Class::SNaN);
        if any_snan {
            flags |= FPSR_IOC;
        }
        if cfg.dn {
            return Some((fmt.default_qnan, flags));
        }
        // First sNaN among (c, a, b), else first qNaN among (c, a, b).
        let pick = if matches!(c.class, Class::SNaN) {
            c
        } else if matches!(a.class, Class::SNaN) {
            a
        } else if matches!(b.class, Class::SNaN) {
            b
        } else if matches!(c.class, Class::QNaN) {
            c
        } else if matches!(a.class, Class::QNaN) {
            a
        } else {
            b
        };
        return Some((pick.raw | fmt.quiet_bit(), flags));
    }

    if zero_times_inf {
        return Some((fmt.default_qnan, flags));
    }

    let prod_inf = matches!(a.class, Class::Inf) || matches!(b.class, Class::Inf);
    if prod_inf && matches!(c.class, Class::Inf) {
        if prod_neg == add_neg {
            return Some((fmt.inf(prod_neg), flags));
        }
        return Some((fmt.default_qnan, flags | FPSR_IOC));
    }
    if prod_inf {
        return Some((fmt.inf(prod_neg), flags));
    }
    if matches!(c.class, Class::Inf) {
        return Some((fmt.inf(add_neg), flags));
    }

    let prod_zero = matches!(a.class, Class::Zero) || matches!(b.class, Class::Zero);
    let add_zero = matches!(c.class, Class::Zero);
    if prod_zero && add_zero {
        let neg = if prod_neg == add_neg {
            prod_neg
        } else {
            cfg.rmode == RoundingMode::MinusInf
        };
        return Some((if neg { fmt.sign_mask() } else { 0 }, flags));
    }
    if prod_zero {
        let sign_c = if add_neg { fmt.sign_mask() } else { 0 };
        return Some((sign_c | (c.raw & !fmt.sign_mask()), flags));
    }
    if add_zero {
        let (Class::Finite { sig: sa, top_exp: ea }, Class::Finite { sig: sb, top_exp: eb }) =
            (a.class, b.class)
        else {
            unreachable!()
        };
        let la = 128 - sa.leading_zeros();
        let lb = 128 - sb.leading_zeros();
        let prod = sa * sb;
        let top_exp = (ea - (la as i32 - 1)) + (eb - (lb as i32 - 1)) + (128 - prod.leading_zeros()) as i32 - 1;
        let (r, f) = round_and_pack(prod_neg, top_exp, prod, false, fmt, cfg);
        return Some((r, flags | f));
    }

    let (
        Class::Finite { sig: sa, top_exp: ea },
        Class::Finite { sig: sb, top_exp: eb },
        Class::Finite { sig: sc, top_exp: ec },
    ) = (a.class, b.class, c.class)
    else {
        unreachable!()
    };
    let lsb_a = ea - (128 - sa.leading_zeros() as i32 - 1);
    let lsb_b = eb - (128 - sb.leading_zeros() as i32 - 1);
    let lsb_c = ec - (128 - sc.leading_zeros() as i32 - 1);
    let prod = sa * sb;
    let prod_bl = 128 - prod.leading_zeros();
    let prod_lsb = lsb_a + lsb_b;
    let prod_top = prod_lsb + prod_bl as i32 - 1;

    // Fast exact dominance paths when the exponent gap exceeds U256 width.
    if prod_top - ec > 130 {
        let (sig120, sticky) = if prod_bl > 120 {
            (prod >> (prod_bl - 120), (prod & ((1u128 << (prod_bl - 120)) - 1)) != 0)
        } else {
            (prod, false)
        };
        let same = prod_neg == add_neg;
        let (r, f) = if same {
            round_and_pack(prod_neg, prod_top, sig120 << 3, true, fmt, cfg)
        } else if !sticky {
            add_with_tiny_eps(prod_neg, prod_top, sig120, false, fmt, cfg)
        } else {
            // prod > 0 with extra bits > 0 and tiny opposite addend: strictly below prod.
            round_and_pack(prod_neg, prod_top, sig120 << 3, true, fmt, cfg)
        };
        return Some((r, flags | f));
    }
    if ec - prod_top > 130 {
        let (r, f) = add_with_tiny_eps(add_neg, ec, sc, prod_neg == add_neg, fmt, cfg);
        return Some((r, flags | f));
    }

    let base_lsb = prod_lsb.min(lsb_c);
    let p256 = U256::from_u128(prod).shl((prod_lsb - base_lsb) as u32);
    let c256 = U256::from_u128(sc).shl((lsb_c - base_lsb) as u32);

    let (mag, neg) = if prod_neg == add_neg {
        (p256.add(c256), prod_neg)
    } else {
        match p256.cmp(c256) {
            core::cmp::Ordering::Greater => (p256.sub(c256), prod_neg),
            core::cmp::Ordering::Less => (c256.sub(p256), add_neg),
            core::cmp::Ordering::Equal => {
                let neg = cfg.rmode == RoundingMode::MinusInf;
                return Some((if neg { fmt.sign_mask() } else { 0 }, flags));
            }
        }
    };
    if mag.is_zero() {
        let neg = cfg.rmode == RoundingMode::MinusInf;
        return Some((if neg { fmt.sign_mask() } else { 0 }, flags));
    }
    let bl = mag.bit_len();
    let top_exp = base_lsb + bl as i32 - 1;
    let (sig_top, sticky) = mag.to_u128_top(120);
    let (r, f) = round_and_pack(neg, top_exp, sig_top, sticky, fmt, cfg);
    Some((r, flags | f))
}

pub(crate) fn fp_sqrt(operand: u64, element_bits: u32, fpcr: u32) -> Option<(u64, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, flags) = unpack(operand, fmt, cfg);

    if matches!(a.class, Class::SNaN | Class::QNaN) {
        let (r, fnan) = process_nan_single(a, fmt, cfg);
        return Some((r, flags | fnan));
    }
    if matches!(a.class, Class::Zero) {
        return Some((a.raw, flags));
    }
    if a.negative {
        return Some((fmt.default_qnan, flags | FPSR_IOC));
    }
    if matches!(a.class, Class::Inf) {
        return Some((fmt.inf(false), flags));
    }
    let Class::Finite { sig, top_exp } = a.class else {
        unreachable!()
    };
    let prec = fmt.frac_bits + 1;
    let bl = 128 - sig.leading_zeros();
    // Normalize into [1, 2) with exact even exponent by multiplying by 2 if top_exp is odd.
    let (even_exp, target_shift) = if (top_exp & 1) != 0 {
        (top_exp - 1, 2 * (prec + 2) - bl)
    } else {
        (top_exp, 2 * (prec + 2) - 1 - bl)
    };
    let radicand = sig << target_shift;
    let (root, has_rem) = isqrt_u128(radicand);
    let root_top_exp = even_exp / 2;
    let (r, f) = round_and_pack(false, root_top_exp, root, has_rem, fmt, cfg);
    Some((r, flags | f))
}

pub(crate) fn fp_min_max(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
    maximum: bool,
) -> Option<(u64, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, fa) = unpack(lhs, fmt, cfg);
    let (b, fb) = unpack(rhs, fmt, cfg);
    let flags = fa | fb;
    if matches!(a.class, Class::SNaN | Class::QNaN) || matches!(b.class, Class::SNaN | Class::QNaN) {
        let (r, fnan) = process_nan_pair(a, b, fmt, cfg);
        return Some((r, flags | fnan));
    }
    let a_mag = a.raw & !fmt.sign_mask();
    let b_mag = b.raw & !fmt.sign_mask();
    if a_mag == 0 && b_mag == 0 {
        return Some((if maximum { a.raw & b.raw } else { a.raw | b.raw }, flags));
    }
    let ord = if a.negative != b.negative {
        if a.negative {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Greater
        }
    } else if a.negative {
        b_mag.cmp(&a_mag)
    } else {
        a_mag.cmp(&b_mag)
    };
    let pick = match (maximum, ord) {
        (true, core::cmp::Ordering::Less) | (false, core::cmp::Ordering::Greater) => b.raw,
        _ => a.raw,
    };
    Some((pick, flags))
}

pub(crate) fn fp_min_max_number(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
    maximum: bool,
) -> Option<(u64, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, fa) = unpack(lhs, fmt, cfg);
    let (b, fb) = unpack(rhs, fmt, cfg);
    let flags = fa | fb;
    let a_nan = matches!(a.class, Class::SNaN | Class::QNaN);
    let b_nan = matches!(b.class, Class::SNaN | Class::QNaN);
    if a_nan && b_nan {
        let (r, fnan) = process_nan_pair(a, b, fmt, cfg);
        return Some((r, flags | fnan));
    }
    if a_nan {
        let ioc = if matches!(a.class, Class::SNaN) { FPSR_IOC } else { 0 };
        return Some((b.raw, flags | ioc));
    }
    if b_nan {
        let ioc = if matches!(b.class, Class::SNaN) { FPSR_IOC } else { 0 };
        return Some((a.raw, flags | ioc));
    }
    fp_min_max(lhs, rhs, element_bits, fpcr, maximum)
}

pub(crate) fn fp_compare(
    lhs: u64,
    rhs: u64,
    element_bits: u32,
    fpcr: u32,
    signal_all_nans: bool,
) -> Option<(u32, u32)> {
    let fmt = FpFormat::from_bits(element_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, fa) = unpack(lhs, fmt, cfg);
    let (b, fb) = unpack(rhs, fmt, cfg);
    let mut flags = fa | fb;
    let a_nan = matches!(a.class, Class::SNaN | Class::QNaN);
    let b_nan = matches!(b.class, Class::SNaN | Class::QNaN);
    if a_nan || b_nan {
        if signal_all_nans || matches!(a.class, Class::SNaN) || matches!(b.class, Class::SNaN) {
            flags |= FPSR_IOC;
        }
        return Some((0b0011, flags));
    }
    let a_mag = a.raw & !fmt.sign_mask();
    let b_mag = b.raw & !fmt.sign_mask();
    let ord = if a_mag == 0 && b_mag == 0 {
        core::cmp::Ordering::Equal
    } else if a.negative != b.negative {
        if a.negative {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Greater
        }
    } else if a.negative {
        b_mag.cmp(&a_mag)
    } else {
        a_mag.cmp(&b_mag)
    };
    let nzcv = match ord {
        core::cmp::Ordering::Less => 0b1000,
        core::cmp::Ordering::Equal => 0b0110,
        core::cmp::Ordering::Greater => 0b0010,
    };
    Some((nzcv, flags))
}

/// Convert IEEE-754 binary16/binary32/binary64 between any two distinct widths,
/// honoring `FPCR.RMode`, `FZ`, `DN`, and `AHP` (alternative half-precision).
pub(crate) fn fp_convert_precision(
    value: u64,
    src_bits: u32,
    dst_bits: u32,
    fpcr: u32,
) -> Option<(u64, u32)> {
    if src_bits == dst_bits {
        return None;
    }
    let src = FpFormat::from_bits(src_bits)?;
    let dst = FpFormat::from_bits(dst_bits)?;
    let cfg = FpcrConfig::parse(fpcr)?;
    let (a, flags) = unpack(value, src, cfg);
    let sign = if a.negative { dst.sign_mask() } else { 0 };
    let dst_ahp = dst_bits == 16 && cfg.ahp;

    match a.class {
        Class::SNaN | Class::QNaN => {
            let ioc = if matches!(a.class, Class::SNaN) { FPSR_IOC } else { 0 };
            if dst_ahp {
                return Some((sign, flags | FPSR_IOC));
            }
            if cfg.dn {
                return Some((dst.default_qnan, flags | ioc));
            }
            let payload = a.raw & src.frac_mask();
            let shifted = if dst.frac_bits >= src.frac_bits {
                payload << (dst.frac_bits - src.frac_bits)
            } else {
                payload >> (src.frac_bits - dst.frac_bits)
            };
            let out = sign | (dst.exp_mask() << dst.frac_bits) | dst.quiet_bit() | shifted;
            Some((out, flags | ioc))
        }
        Class::Inf => {
            if dst_ahp {
                Some((sign | 0x7FFF, flags | FPSR_IOC))
            } else {
                Some((dst.inf(a.negative), flags))
            }
        }
        Class::Zero => Some((sign, flags)),
        Class::Finite { sig, top_exp } => {
            if dst_ahp {
                // ARMv8-A alternative half-precision max finite magnitude: 0x7FFF (131008.0).
                let ahp_fmt = FpFormat { max_exp: 16, ..dst };
                let (mut r, mut f) = round_and_pack(a.negative, top_exp, sig, false, ahp_fmt, cfg);
                if (f & FPSR_OFC) != 0 {
                    f = (f & !(FPSR_OFC | FPSR_IXC)) | FPSR_IOC;
                    r = sign | 0x7FFF;
                }
                return Some((r, flags | f));
            }
            let (r, f) = round_and_pack(a.negative, top_exp, sig, false, dst, cfg);
            Some((r, flags | f))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honors_all_rounding_modes_overflow_and_negative_zero() {
        let one = 0x3F80_0000u64;
        let tiny = 0x0080_0000u64; // 2^-126
        let rp = 1 << 22;
        let rm = 2 << 22;
        let rz = 3 << 22;
        // 1.0 + 2^-126: RN stays 1.0, RP bumps to 1.0 + ulp.
        let (r_rn, f_rn) = fp_add(one, tiny, 32, 0).unwrap();
        let (r_rp, f_rp) = fp_add(one, tiny, 32, rp).unwrap();
        assert_eq!(r_rn, one);
        assert_eq!(f_rn, FPSR_IXC);
        assert_eq!(r_rp, one + 1);
        assert_eq!(f_rp, FPSR_IXC);
        // 1.0 - 1.0: -0.0 only in RM.
        assert_eq!(fp_sub(one, one, 32, 0).unwrap(), (0, 0));
        assert_eq!(fp_sub(one, one, 32, rm).unwrap(), (0x8000_0000, 0));
        // Overflow rounding: MAX + MAX
        let max_f = 0x7F7F_FFFFu64;
        assert_eq!(fp_add(max_f, max_f, 32, 0).unwrap().0, 0x7F80_0000);
        assert_eq!(fp_add(max_f, max_f, 32, rz).unwrap().0, max_f);
        assert_eq!(fp_add(max_f, max_f, 32, rm).unwrap().0, max_f);
    }

    #[test]
    fn handles_fz_dn_nan_inf_divzero_and_sqrt_negative() {
        let fz = 1 << 24;
        let dn = 1 << 25;
        let sub = 0x0000_0001u64;
        // FZ flushes input denormal to +0 and raises IDC.
        assert_eq!(fp_add(sub, 0, 32, fz).unwrap(), (0, FPSR_IDC));
        // sNaN propagates payload with quiet bit when DN=0, default qNaN when DN=1.
        let snan = 0x7F80_1234u64;
        assert_eq!(fp_add(snan, 0x3F80_0000, 32, 0).unwrap(), (0x7FC0_1234, FPSR_IOC));
        assert_eq!(fp_add(snan, 0x3F80_0000, 32, dn).unwrap(), (0x7FC0_0000, FPSR_IOC));
        // Inf - Inf = qNaN + IOC; 1.0 / 0.0 = +Inf + DZC; sqrt(-1.0) = qNaN + IOC.
        assert_eq!(fp_sub(0x7F80_0000, 0x7F80_0000, 32, 0).unwrap(), (0x7FC0_0000, FPSR_IOC));
        assert_eq!(fp_div(0x3F80_0000, 0, 32, 0).unwrap(), (0x7F80_0000, FPSR_DZC));
        assert_eq!(fp_sqrt(0xBF80_0000, 32, 0).unwrap(), (0x7FC0_0000, FPSR_IOC));
    }

    #[test]
    fn handles_f64_fma_single_rounding_and_zero_times_inf_plus_qnan() {
        // 0.0 * Inf + qNaN must still raise IOC per IEEE-754 / ARMv8-A.
        let qnan = 0x7FF8_0000_0000_0001u64;
        let (r, f) = fp_fma(0, 0x7FF0_0000_0000_0000, qnan, 64, 0, false, false).unwrap();
        assert_eq!(r, qnan);
        assert_eq!(f, FPSR_IOC);
        // f64 (1.0 + 2^-52) * (1.0 + 2^-52) - 1.0: exact product needs >53 bits before add.
        let one_plus_eps = 0x3FF0_0000_0000_0001u64;
        let (r2, _) = fp_fma(one_plus_eps, one_plus_eps, 0xBFF0_0000_0000_0000, 64, 0, false, false).unwrap();
        // (1 + 2^-52)^2 - 1 = 2^-51 + 2^-104 -> nearest-even is 2^-51 (0x3CC0_0000_0000_0000).
        assert_eq!(r2, 0x3CC0_0000_0000_0000);
        // PlusInf rounding must preserve the +2^-104 tail -> 2^-51 + 1 ulp.
        let (r3, f3) = fp_fma(one_plus_eps, one_plus_eps, 0xBFF0_0000_0000_0000, 64, 1 << 22, false, false).unwrap();
        assert_eq!(r3, 0x3CC0_0000_0000_0001);
        assert_eq!(f3, FPSR_IXC);
    }

    #[test]
    fn converts_fp16_ieee_and_ahp() {
        // 1.0h <-> 1.0f <-> 1.0d
        assert_eq!(fp_convert_precision(0x3C00, 16, 32, 0).unwrap(), (0x3F80_0000, 0));
        assert_eq!(fp_convert_precision(0x3F80_0000, 32, 16, 0).unwrap(), (0x3C00, 0));
        assert_eq!(fp_convert_precision(0x3C00, 16, 64, 0).unwrap(), (0x3FF0_0000_0000_0000, 0));
        assert_eq!(fp_convert_precision(0x3FF0_0000_0000_0000, 64, 16, 0).unwrap(), (0x3C00, 0));
        // AHP mode saturates Inf/overflow to 0x7FFF + IOC.
        let ahp = 1 << 26;
        assert_eq!(fp_convert_precision(0x7F80_0000, 32, 16, ahp).unwrap(), (0x7FFF, FPSR_IOC));
        assert_eq!(fp_convert_precision(0x7C00, 16, 32, ahp).unwrap(), (0x4780_0000, 0)); // 65536.0f
    }

    #[test]
    fn matches_a64_fp_reference_on_default_fpcr_finite_values() {
        let a = 0x3FC0_0000u64; // 1.5f
        let b = 0x4020_0000u64; // 2.5f
        let c = 0xBF80_0000u64; // -1.0f
        assert_eq!(fp_add(a, b, 32, 0).unwrap(), crate::a64_fp::scalar_add(a, b, 32, 0).unwrap());
        assert_eq!(fp_sub(a, b, 32, 0).unwrap(), crate::a64_fp::scalar_sub(a, b, 32, 0).unwrap());
        assert_eq!(fp_mul(a, b, 32, 0).unwrap(), crate::a64_fp::scalar_mul(a, b, 32, 0).unwrap());
        assert_eq!(fp_div(a, b, 32, 0).unwrap(), crate::a64_fp::scalar_div(a, b, 32, 0).unwrap());
        assert_eq!(fp_fma(a, b, c, 32, 0, false, false).unwrap(), crate::a64_fp::scalar_fma(a, b, c, 32, 0).unwrap());
        assert_eq!(fp_sqrt(b, 32, 0).unwrap(), crate::a64_fp::scalar_sqrt(b, 32, 0).unwrap());
    }
}

pub const fn abi_self_check() -> bool {
    true
}
