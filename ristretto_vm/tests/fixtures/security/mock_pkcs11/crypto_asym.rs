use super::crypto_sym::sha256;
use super::{
    CKA_COEFFICIENT, CKA_EXPONENT_1, CKA_EXPONENT_2, CKA_MODULUS, CKA_PRIME_1, CKA_PRIME_2,
    CKA_PUBLIC_EXPONENT, CKR_DATA_LEN_RANGE, CKR_KEY_HANDLE_INVALID, CKR_SIGNATURE_INVALID,
    CkAttributeType, CkRv,
};
use std::collections::HashMap;
use std::sync::OnceLock;

// 3. BigUint modular exponentiation for RSA-2048 & P-256 ECDSA
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct BigUint {
    // Little-endian base-2^32 limbs
    limbs: Vec<u32>,
}

impl BigUint {
    fn zero() -> Self {
        Self { limbs: Vec::new() }
    }

    pub(crate) fn one() -> Self {
        Self { limbs: vec![1] }
    }

    fn from_u32(v: u32) -> Self {
        if v == 0 {
            Self::zero()
        } else {
            Self { limbs: vec![v] }
        }
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    pub(crate) fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::with_capacity(bytes.len().div_ceil(4));
        let mut i = bytes.len();
        while i > 0 {
            let start = i.saturating_sub(4);
            let mut v = 0u32;
            for &b in &bytes[start..i] {
                v = (v << 8) | u32::from(b);
            }
            limbs.push(v);
            i = start;
        }
        let mut r = Self { limbs };
        r.trim();
        r
    }

    fn from_hex(hex: &str) -> Self {
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        let b = hex.as_bytes();
        let mut i = 0;
        while i + 1 < b.len() {
            let hi = (b[i] as char).to_digit(16).unwrap() as u8;
            let lo = (b[i + 1] as char).to_digit(16).unwrap() as u8;
            bytes.push((hi << 4) | lo);
            i += 2;
        }
        Self::from_be_bytes(&bytes)
    }

    pub(crate) fn to_be_bytes_padded(&self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (idx, &limb) in self.limbs.iter().enumerate() {
            let b = limb.to_be_bytes();
            for j in 0..4 {
                let pos_from_end = idx * 4 + (3 - j);
                if pos_from_end < len {
                    out[len - 1 - pos_from_end] = b[j];
                }
            }
        }
        out
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn bit_len(&self) -> usize {
        if self.limbs.is_empty() {
            return 0;
        }
        let top = *self.limbs.last().unwrap();
        (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
    }

    fn get_bit(&self, idx: usize) -> bool {
        let limb_idx = idx / 32;
        let bit_idx = idx % 32;
        limb_idx < self.limbs.len() && ((self.limbs[limb_idx] >> bit_idx) & 1) != 0
    }

    fn cmp_val(&self, other: &Self) -> std::cmp::Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for i in (0..self.limbs.len()).rev() {
            if self.limbs[i] != other.limbs[i] {
                return self.limbs[i].cmp(&other.limbs[i]);
            }
        }
        std::cmp::Ordering::Equal
    }

    fn add(&self, other: &Self) -> Self {
        let n = self.limbs.len().max(other.limbs.len());
        let mut limbs = Vec::with_capacity(n + 1);
        let mut carry = 0u64;
        for i in 0..n {
            let a = u64::from(*self.limbs.get(i).unwrap_or(&0));
            let b = u64::from(*other.limbs.get(i).unwrap_or(&0));
            let sum = a + b + carry;
            limbs.push(sum as u32);
            carry = sum >> 32;
        }
        if carry != 0 {
            limbs.push(carry as u32);
        }
        let mut r = Self { limbs };
        r.trim();
        r
    }

    fn sub(&self, other: &Self) -> Self {
        let mut limbs = vec![0u32; self.limbs.len()];
        let mut borrow = 0i64;
        for i in 0..self.limbs.len() {
            let a = i64::from(self.limbs[i]);
            let b = i64::from(*other.limbs.get(i).unwrap_or(&0));
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            limbs[i] = diff as u32;
        }
        let mut r = Self { limbs };
        r.trim();
        r
    }

    fn mul(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let mut limbs = vec![0u32; self.limbs.len() + other.limbs.len()];
        for i in 0..self.limbs.len() {
            let mut carry = 0u64;
            let ai = u64::from(self.limbs[i]);
            for j in 0..other.limbs.len() {
                let prod = ai * u64::from(other.limbs[j]) + u64::from(limbs[i + j]) + carry;
                limbs[i + j] = prod as u32;
                carry = prod >> 32;
            }
            limbs[i + other.limbs.len()] = carry as u32;
        }
        let mut r = Self { limbs };
        r.trim();
        r
    }

    fn shl1(&mut self) {
        let mut carry = 0u32;
        for limb in &mut self.limbs {
            let next_carry = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next_carry;
        }
        if carry != 0 {
            self.limbs.push(carry);
        }
    }

    pub(crate) fn rem(&self, modulus: &Self) -> Self {
        if self.cmp_val(modulus) == std::cmp::Ordering::Less {
            return self.clone();
        }
        let mut r = Self::zero();
        for bit in (0..self.bit_len()).rev() {
            r.shl1();
            if self.get_bit(bit) {
                if r.limbs.is_empty() {
                    r.limbs.push(1);
                } else {
                    r.limbs[0] |= 1;
                }
            }
            if r.cmp_val(modulus) != std::cmp::Ordering::Less {
                r = r.sub(modulus);
            }
        }
        r
    }

    fn add_mod(&self, other: &Self, m: &Self) -> Self {
        let s = self.add(other);
        if s.cmp_val(m) != std::cmp::Ordering::Less {
            s.sub(m)
        } else {
            s
        }
    }

    fn sub_mod(&self, other: &Self, m: &Self) -> Self {
        if self.cmp_val(other) != std::cmp::Ordering::Less {
            self.sub(other)
        } else {
            self.add(m).sub(other)
        }
    }

    fn mul_mod(&self, other: &Self, m: &Self) -> Self {
        self.mul(other).rem(m)
    }

    fn mod_pow(&self, exp: &Self, m: &Self) -> Self {
        let mut res = Self::one();
        let mut base = self.rem(m);
        for bit in 0..exp.bit_len() {
            if exp.get_bit(bit) {
                res = res.mul_mod(&base, m);
            }
            base = base.mul_mod(&base, m);
        }
        res
    }

    // Modular inverse for prime modulus m via Fermat's little theorem: a^(m-2) mod m
    fn mod_inv_prime(&self, m: &Self) -> Self {
        let two = Self::from_u32(2);
        let exp = m.sub(&two);
        self.mod_pow(&exp, m)
    }
}

// Verified 2048-bit RSA CRT test key constants (e = 65537)
pub(crate) const RSA_N_HEX: &str = "acb6f23d733233a8dbbcdf019a9e36c0e795116fa7331e45bf1d08b74f31e7ad2503d6ab3411b707a3c5569316d3447e50ab06d3cc4545f5a8afe17890d2f72946b64ff2bfe74bd324a983eeda12f7cd1574ddff22b43add788962fd867ecef8e26109ba6e22fe0b43896f33c9c86e9e9dee49b3966daf7718468d21ce6538c0ee59add0ee9103de4e9b57ac289660bfb90c6270490fbb58d12e4c82b554d3da80645efd5f498d9752256fb2e1755407f086efc44c6279e9647f64d8f2ce9b9cb40cdf76ed4ba9f94df4ee67b5df41fb999ad16f8eab6a2f4ae63c7e35b4f412b4108716130be2a23b401232988b131774800895d859ec42d696acead9f241f3";
pub(crate) const RSA_D_HEX: &str = "357c7c5d2259081d815b26b6a0f2e122f134bd4f15f8e325974f3efd41a5c348dfff25d224105e5d9bce87868a99878b14a13a3e89f263fd752d6e863f574dda76ff0b9831ecc7930e35fed90fa8b31bcc4ac25afa1cd563f3a99c41c60e6c3b3023fbf6c397cb93a26923ca66714f2c88dd1beee52577a2ca9e42a396fecac99630902ced3db053d32d88d5178a744764a06f379b24a96e3935bc680d330edd461d2ce458d0361544960f39600c4d8b758a0de8c7cc9471dc0297bfa55198dcd28548038abee0a5a3c108a0ecbd801fe0417b91a4c39dbbf1d1aa84192a4129857f0b4b21b78b054922141a1834065fa99e31efb7181cef7593cacdddd139d1";
pub(crate) const RSA_P_HEX: &str = "defb733591caeeac746ca22ba9afe4c1af0154f3c46f482006daf45ec286180880f17d0d21c976a4ac45e1f42100c31c658ea196c42aa25c9157e9f475b2456936d1ef311f77ea83327b37debe903a96449257a0e75be29b0d87f81d50be56b7924bea92457af2bf3ae6255c688595e213804bf8df4604774cdbbf41afa52031";
pub(crate) const RSA_Q_HEX: &str = "c64a02cf83b7869a8ed7cea6e4a90537cdf773fbf96b58838feb2c52c676835b84acb274421c225b6d61041ff967554e0434a98a5da61d15616e2843902917d720982a5df315202eb724f84580f17ce652188dd94521113b1ad4a926db55adf3b92cc8a297bdd84b8a8de3ede41c704a2f690744a20bbcdd18952d6066e6ff63";
pub(crate) const RSA_DP_HEX: &str = "8d8cac072ea4d73c6cafe586b8326b923449312789e466b1c6084aa6b8eface4010ecba6817345b8a58fbb2f619ffd3bd29067adb09babf3fd6404a565eda438754f717b0a91f23214e2b985d20cf6d41b7596e112dd768d9d5a5a3c29dc9a69f019f72fa1a1b9e5813b462e523fb2f510121aa842fc4cab7b03e876874cd891";
pub(crate) const RSA_DQ_HEX: &str = "a9374fdeb7914f1567015421a8d174da82b2c2102e72253f60fa5900eacd089c7944c7a5df25134ce2b3004a2914bdffae2722e829b330eea60ed3dd9490fcff619979ce633b8c1351c802f78d6a882425bb3e9244244c081c858f34d1c8f482216cce6bb303182a9f3b27604462e090ee94bad71f52d501f9909500c7d029f1";
pub(crate) const RSA_QI_HEX: &str = "23b88712934e6bdce937470326e324c335f53522784b67cf6ea7095c81cc7fdb5462f0ba377995186378391135c37d95c11f626b09d0740868848eccfbf2a3146a3b76572c84cb618c75e46ddbe1920e1093edbac19f51c64c38ef3fbe723e20f85f3dd13d2996e923dc4eaf2bd6dc4b765dd6eef7c9235f82c1e0711861b4cd";
pub(crate) const RSA_E_BYTES: &[u8] = &[0x01, 0x00, 0x01];

pub(crate) const SHA256_DIGEST_INFO_PREFIX: &[u8] = &[
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05,
    0x00, 0x04, 0x20,
];

pub(crate) fn hex_to_bytes(hex: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex.len() / 2);
    let b = hex.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = (b[i] as char).to_digit(16).unwrap() as u8;
        let lo = (b[i + 1] as char).to_digit(16).unwrap() as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

fn rsa_pkcs1_v15_pad(msg: &[u8], mod_len: usize) -> Result<Vec<u8>, CkRv> {
    if msg.len() + 11 > mod_len {
        return Err(CKR_DATA_LEN_RANGE);
    }
    let mut em = vec![0xFFu8; mod_len];
    em[0] = 0x00;
    em[1] = 0x01;
    let sep = mod_len - msg.len() - 1;
    em[sep] = 0x00;
    em[sep + 1..].copy_from_slice(msg);
    Ok(em)
}

pub(crate) fn rsa_sign_crt(
    attrs: &HashMap<CkAttributeType, Vec<u8>>,
    payload: &[u8],
) -> Result<Vec<u8>, CkRv> {
    let n_bytes = attrs.get(&CKA_MODULUS).ok_or(CKR_KEY_HANDLE_INVALID)?;
    let p = BigUint::from_be_bytes(attrs.get(&CKA_PRIME_1).ok_or(CKR_KEY_HANDLE_INVALID)?);
    let q = BigUint::from_be_bytes(attrs.get(&CKA_PRIME_2).ok_or(CKR_KEY_HANDLE_INVALID)?);
    let dp = BigUint::from_be_bytes(attrs.get(&CKA_EXPONENT_1).ok_or(CKR_KEY_HANDLE_INVALID)?);
    let dq = BigUint::from_be_bytes(attrs.get(&CKA_EXPONENT_2).ok_or(CKR_KEY_HANDLE_INVALID)?);
    let qi = BigUint::from_be_bytes(attrs.get(&CKA_COEFFICIENT).ok_or(CKR_KEY_HANDLE_INVALID)?);

    let em = rsa_pkcs1_v15_pad(payload, n_bytes.len())?;
    let m = BigUint::from_be_bytes(&em);
    let m1 = m.mod_pow(&dp, &p);
    let m2 = m.mod_pow(&dq, &q);
    let diff = m1.sub_mod(&m2.rem(&p), &p);
    let h = qi.mul_mod(&diff, &p);
    let s = m2.add(&h.mul(&q));
    Ok(s.to_be_bytes_padded(n_bytes.len()))
}

pub(crate) fn rsa_verify_pub(
    attrs: &HashMap<CkAttributeType, Vec<u8>>,
    payload: &[u8],
    sig: &[u8],
) -> Result<(), CkRv> {
    let n_bytes = attrs.get(&CKA_MODULUS).ok_or(CKR_KEY_HANDLE_INVALID)?;
    let e_bytes = attrs
        .get(&CKA_PUBLIC_EXPONENT)
        .ok_or(CKR_KEY_HANDLE_INVALID)?;
    if sig.len() != n_bytes.len() {
        return Err(CKR_SIGNATURE_INVALID);
    }
    let n = BigUint::from_be_bytes(n_bytes);
    let e = BigUint::from_be_bytes(e_bytes);
    let s = BigUint::from_be_bytes(sig);
    let expected = rsa_pkcs1_v15_pad(payload, n_bytes.len())?;
    let recovered = s.mod_pow(&e, &n).to_be_bytes_padded(n_bytes.len());
    if recovered == expected {
        Ok(())
    } else {
        Err(CKR_SIGNATURE_INVALID)
    }
}

// 4. NIST P-256 (secp256r1) ECDSA
pub(crate) const P256_OID_DER: &[u8] =
    &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];

pub(crate) struct P256Curve {
    pub(crate) p: BigUint,
    pub(crate) n: BigUint,
    pub(crate) b: BigUint,
    pub(crate) gx: BigUint,
    pub(crate) gy: BigUint,
}

pub(crate) fn p256() -> &'static P256Curve {
    static CURVE: OnceLock<P256Curve> = OnceLock::new();
    CURVE.get_or_init(|| P256Curve {
        p: BigUint::from_hex("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff"),
        n: BigUint::from_hex("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551"),
        b: BigUint::from_hex("5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b"),
        gx: BigUint::from_hex("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"),
        gy: BigUint::from_hex("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"),
    })
}

#[derive(Clone)]
pub(crate) enum EcPoint {
    Infinity,
    Affine(BigUint, BigUint),
}

fn ec_double(pt: &EcPoint, c: &P256Curve) -> EcPoint {
    let EcPoint::Affine(x, y) = pt else {
        return EcPoint::Infinity;
    };
    if y.is_zero() {
        return EcPoint::Infinity;
    }
    let three = BigUint::from_u32(3);
    let two = BigUint::from_u32(2);
    // lambda = (3*x^2 - 3) / (2*y) mod p  (since a = -3 mod p)
    let num = three
        .mul_mod(&x.mul_mod(x, &c.p), &c.p)
        .sub_mod(&three, &c.p);
    let den = two.mul_mod(y, &c.p).mod_inv_prime(&c.p);
    let lam = num.mul_mod(&den, &c.p);
    let xr = lam.mul_mod(&lam, &c.p).sub_mod(&two.mul_mod(x, &c.p), &c.p);
    let yr = lam.mul_mod(&x.sub_mod(&xr, &c.p), &c.p).sub_mod(y, &c.p);
    EcPoint::Affine(xr, yr)
}

fn ec_add(p1: &EcPoint, p2: &EcPoint, c: &P256Curve) -> EcPoint {
    match (p1, p2) {
        (EcPoint::Infinity, q) => q.clone(),
        (p, EcPoint::Infinity) => p.clone(),
        (EcPoint::Affine(x1, y1), EcPoint::Affine(x2, y2)) => {
            if x1 == x2 {
                if y1 == y2 {
                    return ec_double(p1, c);
                }
                return EcPoint::Infinity;
            }
            let num = y2.sub_mod(y1, &c.p);
            let den = x2.sub_mod(x1, &c.p).mod_inv_prime(&c.p);
            let lam = num.mul_mod(&den, &c.p);
            let xr = lam.mul_mod(&lam, &c.p).sub_mod(x1, &c.p).sub_mod(x2, &c.p);
            let yr = lam.mul_mod(&x1.sub_mod(&xr, &c.p), &c.p).sub_mod(y1, &c.p);
            EcPoint::Affine(xr, yr)
        }
    }
}

pub(crate) fn ec_scalar_mul(k: &BigUint, pt: &EcPoint, c: &P256Curve) -> EcPoint {
    let mut acc = EcPoint::Infinity;
    let mut base = pt.clone();
    for bit in 0..k.bit_len() {
        if k.get_bit(bit) {
            acc = ec_add(&acc, &base, c);
        }
        base = ec_double(&base, c);
    }
    acc
}

pub(crate) fn ecdsa_p256_sign(d_bytes: &[u8], hash: &[u8]) -> Result<Vec<u8>, CkRv> {
    let c = p256();
    let d = BigUint::from_be_bytes(d_bytes).rem(&c.n);
    let z = BigUint::from_be_bytes(&hash[..hash.len().min(32)]).rem(&c.n);
    // Deterministic nonce k derived from SHA-256(d || hash)
    let mut seed = Vec::with_capacity(64);
    seed.extend_from_slice(&d.to_be_bytes_padded(32));
    seed.extend_from_slice(hash);
    let k_hash = sha256(&seed);
    let mut k = BigUint::from_be_bytes(&k_hash).rem(&c.n);
    if k.is_zero() {
        k = BigUint::one();
    }
    let g = EcPoint::Affine(c.gx.clone(), c.gy.clone());
    let EcPoint::Affine(rx, _) = ec_scalar_mul(&k, &g, c) else {
        return Err(CKR_SIGNATURE_INVALID);
    };
    let r = rx.rem(&c.n);
    let k_inv = k.mod_inv_prime(&c.n);
    let s = k_inv.mul_mod(&z.add_mod(&r.mul_mod(&d, &c.n), &c.n), &c.n);
    let mut sig = Vec::with_capacity(64);
    sig.extend_from_slice(&r.to_be_bytes_padded(32));
    sig.extend_from_slice(&s.to_be_bytes_padded(32));
    Ok(sig)
}

pub(crate) fn ecdsa_p256_verify(ec_point_der: &[u8], hash: &[u8], sig: &[u8]) -> Result<(), CkRv> {
    if sig.len() != 64 {
        return Err(CKR_SIGNATURE_INVALID);
    }
    // Unwrap DER OCTET STRING (0x04, 0x41, 0x04, X(32), Y(32)) or raw uncompressed 0x04||X||Y
    let raw_pt = if ec_point_der.len() == 67 && ec_point_der[0] == 0x04 && ec_point_der[1] == 0x41 {
        &ec_point_der[2..]
    } else if ec_point_der.len() == 65 && ec_point_der[0] == 0x04 {
        ec_point_der
    } else {
        return Err(CKR_KEY_HANDLE_INVALID);
    };
    if raw_pt[0] != 0x04 {
        return Err(CKR_KEY_HANDLE_INVALID);
    }
    let c = p256();
    let q = EcPoint::Affine(
        BigUint::from_be_bytes(&raw_pt[1..33]),
        BigUint::from_be_bytes(&raw_pt[33..65]),
    );
    let r = BigUint::from_be_bytes(&sig[..32]);
    let s = BigUint::from_be_bytes(&sig[32..64]);
    if r.is_zero()
        || s.is_zero()
        || r.cmp_val(&c.n) != std::cmp::Ordering::Less
        || s.cmp_val(&c.n) != std::cmp::Ordering::Less
    {
        return Err(CKR_SIGNATURE_INVALID);
    }
    let z = BigUint::from_be_bytes(&hash[..hash.len().min(32)]).rem(&c.n);
    let w = s.mod_inv_prime(&c.n);
    let u1 = z.mul_mod(&w, &c.n);
    let u2 = r.mul_mod(&w, &c.n);
    let g = EcPoint::Affine(c.gx.clone(), c.gy.clone());
    let p1 = ec_scalar_mul(&u1, &g, c);
    let p2 = ec_scalar_mul(&u2, &q, c);
    let EcPoint::Affine(x, _) = ec_add(&p1, &p2, c) else {
        return Err(CKR_SIGNATURE_INVALID);
    };
    if x.rem(&c.n) == r {
        Ok(())
    } else {
        Err(CKR_SIGNATURE_INVALID)
    }
}
