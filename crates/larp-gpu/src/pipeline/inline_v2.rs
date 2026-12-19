//! Late carrier selection for native, fixed space2 bindings. Work from the
//! final host ABI, never re-run promotion, SGPR allocation or resource tracking.
//! The old t252 paths (even aliases of selected views) are completely opaque.
use super::{Shader, Translated, blobs, host, inline_cs};
use larp_pipeline::{Cache, CacheKey};
use larp_shader::{
    Container, FourCC, HwStage, RootType,
    emit::{self, HostShader, UserData},
};
use std::sync::{Arc, Mutex, OnceLock};

mod dxil;

pub(crate) const SRV: u32 = 0x500;
pub(crate) const UAV: u32 = 0x600;

fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
        && !std::env::var("LARP_UNIFIED_ABI_PLANNER")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
        && emit::promote_bindings_enabled()
}
pub(crate) fn compute() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled("LARP_INLINE_COMPUTE_V2"))
}
pub(crate) fn graphics() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled("LARP_INLINE_GRAPHICS_BIND"))
}
pub(crate) fn tagged(root: RootType) -> bool {
    matches!(root, RootType::Other(SRV..=0x6ff))
}
pub(super) fn valid_shape(class: u32, shape: u8) -> bool {
    matches!(class, SRV | UAV)
        && match shape & 0x7f {
            1 | 2 | 4 | 7 | 10 => true,
            5 => class == SRV,
            // Keep raw descriptors and their original shift ordinals together.
            _ => false,
        }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Reason {
    Replacement,
    Rule,
    Special,
    HalfOrIndexed,
    NoTarget,
    NoUserBuffer,
    Shape,
    Capacity,
    Root,
    Abi,
    Bitcode,
    Validation,
    #[cfg(test)]
    Selected,
    #[cfg(test)]
    Translation,
}
#[derive(Default)]
struct Census(u32);
impl Census {
    fn mark(&mut self, r: Reason) {
        self.0 |= 1 << r as u32;
    }
    fn check(&mut self, r: Reason, failed: bool) {
        if failed {
            self.mark(r)
        }
    }
}
fn exclude(bytes: &[u8], hash: &str, stage: &str, base: &HostShader, c: &mut Census) -> Result<(), Reason> {
    let graphics = base.stage != HwStage::Cs;
    let special_word = |u: &UserData| {
        tagged(u.root)
            || inline_cs::tagged(u.root)
            || matches!(u.root,RootType::Other(t)
            if t==emit::USER_VIEW_ADDRESS || t==emit::USER_VIEW_ADDRESS+1
                || t==emit::USER_MEMORY_BASE || t==emit::USER_QUAD_MASK)
    };
    let checks = [
        (
            Reason::Replacement,
            crate::shader_replace::has(hash, stage) || crate::shader_cache::postfx_strips(bytes).any(),
        ),
        (
            Reason::Rule,
            matches!(hash, "2f03a2df10503cef" | "9991e29feaa26e3e" | "9a33a94e28209a2f")
                || crate::shader_replace::heap_structures(hash)
                || u64::from_str_radix(hash, 16).map_or(true, emit::sites::listed)
                || emit::rules_for(bytes) != [0; 32],
        ),
        (
            Reason::Special,
            bytes.is_empty()
                || !matches!(base.stage, HwStage::Cs | HwStage::Vs | HwStage::Ps | HwStage::Ms)
                || base
                    .root_srvs
                    .iter()
                    .any(|&r| r == emit::SLOT_MEMORY || emit::sites::is_rtas_slot(r))
                || base.root_uavs.contains(&emit::SLOT_FAULTS)
                || graphics && (!base.root_uavs.is_empty() || !base.promoted_table_uavs.is_empty())
                || base.user_data.iter().any(special_word),
        ),
        (
            Reason::HalfOrIndexed,
            !base.half_views.is_empty() || base.half_accesses != 0 || !base.root_indexed_views.is_empty(),
        ),
    ];
    for (r, failed) in checks {
        c.check(r, failed)
    }
    checks.into_iter().find(|x| x.1).map_or(Ok(()), |x| Err(x.0))
}

// The movable ranges are a suffix of standalone SRVs, the entire SRV
// bundle, and/or the entire UAV range. Consequently the only insertion
// points are immediately before the residual bundle and before UAVs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Choice {
    own: usize,
    bundle: usize,
    writes: usize,
    cost: u32,
}
impl Choice {
    fn count(self) -> usize {
        self.own + self.bundle + self.writes
    }
    fn benefit(self) -> (usize, usize) {
        (
            self.bundle + self.writes,
            self.own + usize::from(self.bundle > 0) + usize::from(self.writes > 0),
        )
    }
}
type Binding = (u8, u8, u32, u8);
fn choices(s: &HostShader, c: &mut Census) -> Vec<Choice> {
    let (own, bundle) = s.table_srv_split();
    let uavs = &s.promoted_table_uavs;
    let start = s.user_data.iter().map(|u| u.index.saturating_add(1)).max().unwrap_or(0);
    let mut options = vec![Choice {
        cost: s.root_dwords(),
        ..Default::default()
    }];
    c.check(Reason::NoTarget, own.is_empty() && bundle.is_empty() && uavs.is_empty());
    c.check(Reason::NoUserBuffer, start == 0);
    if start == 0 || start >= 64 || s.root_dwords() > 64 {
        c.check(Reason::Root, start >= 64 || s.root_dwords() > 64);
        return options;
    }
    let valid = |class, b: &Binding| valid_shape(class, b.3);
    let n = own.iter().rev().take_while(|b| valid(SRV, b)).count();
    let b = bundle.iter().all(|v| valid(SRV, v));
    let u = uavs.iter().all(|v| valid(UAV, v));
    c.check(Reason::Shape, n != own.len() || !b || !u);
    for own in 0..=n {
        for bundle in 0..=usize::from(b && !bundle.is_empty()) {
            for writes in 0..=usize::from(u && !uavs.is_empty()) {
                let mut x = Choice {
                    own,
                    bundle: bundle * s.table_srv_split().1.len(),
                    writes: writes * uavs.len(),
                    cost: 0,
                };
                if x.count() == 0 {
                    continue;
                }
                if x.count() > host::VIEW_INPUTS {
                    c.mark(Reason::Capacity);
                    continue;
                }
                x.cost = s.root_dwords() - (own + bundle + writes) as u32
                    + (start + x.count() as u32).next_multiple_of(4)
                    - s.user_data_dwords();
                if x.cost > 64 {
                    c.mark(Reason::Root);
                    continue;
                }
                options.push(x);
            }
        }
    }
    options.sort_by_key(|x| std::cmp::Reverse((x.benefit(), std::cmp::Reverse(x.cost))));
    options
}

#[derive(Debug, Clone, Copy)]
struct Move {
    reg: u8,
    uav: bool,
    shape: u8,
    word: u32,
}
fn plan(base: &HostShader, x: Choice) -> Option<(HostShader, Vec<Move>)> {
    if x.count() == 0 {
        return None;
    }
    let mut s = base.clone();
    s.dxil.clear();
    let mut moved = Vec::new();
    let mut word = s.user_data.iter().map(|u| u.index).max()?.checked_add(1)?;
    let (own, bundle) = base.table_srv_split();
    let start = own.len().checked_sub(x.own)?;
    let end = own.len() + x.bundle;
    if x.bundle != 0 && x.bundle != bundle.len() || x.writes != 0 && x.writes != base.promoted_table_uavs.len() {
        return None;
    }
    for (uav, range) in [
        (false, &base.promoted_table_srvs[start..end]),
        (true, &base.promoted_table_uavs[..x.writes]),
    ] {
        for &(reg, slot, entry, shape) in range {
            let class = if uav { UAV } else { SRV };
            if !valid_shape(class, shape) || word >= 64 {
                return None;
            }
            s.user_data.push(UserData {
                index: word,
                slot,
                dword: entry.checked_mul(8)?,
                root: RootType::Other(class + u32::from(shape)),
            });
            moved.push(Move { reg, uav, shape, word });
            word += 1;
        }
    }
    s.promoted_table_srvs.drain(start..end);
    if x.bundle != 0 {
        s.promoted_bundle = 0
    }
    s.promoted_table_uavs.drain(..x.writes);
    if s.root_dwords() != x.cost {
        return None;
    }
    host::InlinePlan::decode(&s)?;
    Some((s, moved))
}

// v1 keyed the entire parent file. Omit just the v2 wiring when computing
// that legacy fingerprint. Changes to the v1 pass still invalidate it.
pub(super) fn legacy_pass() -> blake3::Hash {
    let source = include_str!("../pipeline.rs");
    let crlf = source.contains("\r\n");
    let s = source
        .replace("\r\n", "\n")
        .replace(
            "super::inline_v2::legacy_pass()",
            r#"blake3::hash(include_bytes!("pipeline.rs"))"#,
        )
        .replace("pub(crate) mod inline_v2;\n\n", "")
        .replace(
            "\n            .or_else(|| inline_v2::specialize(container, hash, host))",
            "",
        );
    blake3::hash(if crlf { s.replace('\n', "\r\n") } else { s }.as_bytes())
}

fn cache_key(bytes: &[u8], base: &HostShader, out: &HostShader, moves: &[Move], partner: &[u8; 32]) -> CacheKey {
    static PASS: OnceLock<blake3::Hash> = OnceLock::new();
    let mut h = blake3::Hasher::new();
    h.update(
        PASS.get_or_init(|| {
            let mut h = blake3::Hasher::new();
            for source in [
                include_str!("inline_v2.rs"),
                include_str!("inline_v2/dxil.rs"),
                include_str!("host.rs"),
                include_str!("../draw/inline_bind.rs"),
                include_str!("../draw.rs"),
                include_str!("../pipeline.rs"),
            ] {
                h.update(blake3::hash(source.as_bytes()).as_bytes());
            }
            h.finalize()
        })
        .as_bytes(),
    );
    h.update(emit::key::SOURCES_DIGEST.as_bytes());
    h.update(&crate::shader_cache::translation_settings());
    h.update(&emit::rules_for(bytes));
    h.update(blake3::hash(bytes).as_bytes());
    h.update(partner);
    h.update(&crate::shader_cache::abi_digest(base));
    h.update(blake3::hash(&base.dxil).as_bytes());
    h.update(&crate::shader_cache::abi_digest(out));
    for m in moves {
        h.update(&[m.reg, m.uav as u8, m.shape, m.word as u8]);
    }
    CacheKey::for_version("shader.inline-v2.native", 2, h.finalize().as_bytes())
}
fn decode(key: &CacheKey, out: &HostShader, body: &[u8]) -> Option<Vec<u8>> {
    let (data, sum) = body.split_at_checked(body.len().checked_sub(32)?)?;
    if blake3::keyed_hash(key.as_bytes(), data).as_bytes() != sum {
        return None;
    }
    let (abi, code) = data.split_at_checked(32)?;
    let c = Container::parse(code).ok()?;
    if abi != crate::shader_cache::abi_digest(out)
        || c.size != code.len()
        || c.digest != emit::container_digest(code)
    {
        return None;
    }
    host::InlinePlan::decode(out)?;
    Some(code.to_vec())
}

fn validate(bytes: &[u8]) -> Result<(), Reason> {
    thread_local! {
        static VALIDATOR:std::cell::RefCell<Option<emit::validator::Validator>>=
            std::cell::RefCell::new(emit::validator::Validator::load(emit::validator::Validator::default_path().as_deref()).ok());
    }
    VALIDATOR.with_borrow_mut(|v| {
        v.as_mut()
            .ok_or(Reason::Validation)?
            .validate(&mut bytes.to_vec())
            .map_err(|e| {
                #[cfg(test)]
                eprintln!("inline v2: {e}");
                tracing::debug!(%e,"inline v2 validation refused");
                Reason::Validation
            })
    })
}
fn derive(
    bytes: &[u8],
    base: &HostShader,
    x: Choice,
    partner: &[u8; 32],
    disk: Option<&Cache>,
) -> Result<HostShader, Reason> {
    let (mut out, moves) = plan(base, x).ok_or(Reason::Abi)?;
    let key = cache_key(bytes, base, &out, &moves, partner);
    if let Some(cache) = disk
        && let Ok(body) = std::fs::read(cache.path_for(&key))
        && let Some(code) = decode(&key, &out, &body)
    {
        out.dxil = code;
        return Ok(out);
    }
    let zero = base
        .user_data
        .iter()
        .find(|u| u.root == RootType::Other(emit::USER_ZERO))
        .map(|u| u.index);
    if base.stage != HwStage::Cs && emit::host_nvidia() && zero.is_none() {
        return Err(Reason::Abi);
    }
    out.dxil = dxil::rewrite(
        &base.dxil,
        &moves,
        base.user_data_dwords(),
        out.user_data_dwords(),
        zero,
    )
    .ok_or(Reason::Bitcode)?;
    validate(&out.dxil)?;
    if let Some(cache) = disk {
        let mut body = crate::shader_cache::abi_digest(&out).to_vec();
        body.extend(&out.dxil);
        body.extend(blake3::keyed_hash(key.as_bytes(), &body).as_bytes());
        if let Err(e) = cache.store(&key, &body) {
            tracing::debug!(%e,"inline v2 cache write failed")
        }
    }
    Ok(out)
}
fn disk() -> Option<&'static Cache> {
    static CACHE: OnceLock<Option<Cache>> = OnceLock::new();
    blobs::dir().and_then(|dir| {
        CACHE
            .get_or_init(|| Cache::open(dir.join("inline-v2-native-2")).ok())
            .as_ref()
    })
}
pub(super) fn specialize(bytes: &[u8], hash: &str, base: &HostShader) -> Option<HostShader> {
    if !compute() || base.stage != HwStage::Cs {
        return None;
    }
    let mut c = Census::default();
    exclude(bytes, hash, "compute", base, &mut c).ok()?;
    let x = *choices(base, &mut c).first()?;
    derive(bytes, base, x, &[0; 32], disk()).ok()
}

thread_local! {static TRYING:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}
pub(super) fn trying_pair() -> bool {
    TRYING.get()
}

fn pairs(a: &[Choice], b: &[Choice]) -> Vec<[Choice; 2]> {
    let mut r = Vec::new();
    for &left in a {
        for &right in b {
            if left.cost + right.cost <= 64 && left.count() + right.count() != 0 {
                r.push([left, right])
            }
        }
    }
    r.sort_by_key(|[a, b]| {
        let (x, y) = a.benefit();
        let (u, v) = b.benefit();
        std::cmp::Reverse((x + u, y + v, std::cmp::Reverse(a.cost + b.cost), b.count()))
    });
    r
}

// Many PSOs differ only in fixed state. Share the immutable variant while
// any of them is live. A failed proof is remembered for that exact pair.
fn variant(
    shader: &Shader,
    base: &HostShader,
    choice: Choice,
    pair: &[u8; 32],
    index: usize,
) -> Option<Arc<Shader>> {
    use std::{
        collections::HashMap,
        sync::{LazyLock, Weak},
    };
    type Variants = HashMap<([u8; 32], usize), Option<Weak<Shader>>>;
    static VARIANTS: LazyLock<Mutex<Variants>> = LazyLock::new(Default::default);
    let key = (*pair, index);
    let lock = || VARIANTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = lock().get(&key) {
        if let Some(live) = entry.as_ref()?.upgrade() {
            return Some(live);
        }
    }
    let stage = derive(&shader.container, base, choice, pair, disk())
        .ok()
        .map(|out| owned(shader, shader.translated().expect("checked native stage"), out));
    let mut cache = lock();
    if let Some(live) = cache.get(&key).and_then(Option::as_ref).and_then(Weak::upgrade) {
        return Some(live);
    }
    cache.insert(key, stage.as_ref().map(Arc::downgrade));
    stage
}

fn owned(shader: &Shader, t: &Translated, mut host: HostShader) -> Arc<Shader> {
    let dxil = Arc::from(std::mem::take(&mut host.dxil));
    let selected = Translated {
        host,
        used: t.used.clone(),
        stores: t.stores,
        stores_by_address: t.stores_by_address,
        stores_images: t.stores_images,
        threads: t.threads,
        replaced: false,
        dxil: Mutex::new(Some(dxil)),
        plan: OnceLock::new(),
    };
    Arc::new(Shader {
        stage: shader.stage,
        hash: shader.hash.clone(),
        cull: shader.cull,
        container: shader.container.clone(),
        builder_spilled: OnceLock::new(),
        compile_started: Default::default(),
        translated: OnceLock::from(Some(selected)),
        unreplaced: OnceLock::new(),
        quad: OnceLock::new(),
    })
}

pub(super) fn try_pair<T>(shaders: &[Arc<Shader>], build: impl FnOnce(&[Arc<Shader>]) -> Option<T>) -> Option<T> {
    let first = shaders.iter().find(|s| matches!(s.stage, "mesh" | "vertex"))?;
    let pixel = shaders.iter().find(|s| s.stage == "pixel");
    if shaders.len() != 1 + usize::from(pixel.is_some()) {
        return None;
    }
    let stages = std::iter::once(first).chain(pixel).collect::<Vec<_>>();
    let mut bases = Vec::new();
    let mut options = [vec![Choice::default()], vec![Choice::default()]];
    let mut identity = blake3::Hasher::new();
    identity.update(&crate::shader_cache::translation_settings());
    for (i, s) in stages.iter().enumerate() {
        let t = s.translated()?;
        if t.replaced
            || t.stores
            || t.stores_by_address
            || t.stores_images
            || crate::shader_replace::stage_name(t.host.stage) != Some(s.stage)
        {
            return None;
        }
        let mut c = Census::default();
        exclude(&s.container, &s.hash, s.stage, &t.host, &mut c).ok()?;
        let mut base = t.host.clone();
        base.dxil = s.dxil_bytes(false, false)?.to_vec();
        identity.update(blake3::hash(&s.container).as_bytes());
        identity.update(&crate::shader_cache::abi_digest(&base));
        identity.update(blake3::hash(&base.dxil).as_bytes());
        options[i] = choices(&base, &mut c);
        bases.push(base);
    }
    if bases.iter().map(HostShader::root_dwords).sum::<u32>() > 64 {
        return None;
    }
    let choices = pairs(&options[0], &options[1]);
    if choices.is_empty() {
        return None;
    }
    if first.stage == "mesh"
        && pixel.is_some()
        && emit::link_mesh(&first.container, &bases[0].dxil, &bases[1].dxil, false)
            .ok()?
            .is_some()
    {
        return None;
    }
    let mut failed = [false; 2];
    for candidate in choices {
        if candidate.iter().enumerate().any(|(i, x)| failed[i] && x.count() > 0) {
            continue;
        }
        let mut selected = Vec::new();
        let mut pair = identity.clone();
        for x in candidate {
            pair.update(&[x.own as u8, x.bundle as u8, x.writes as u8]);
        }
        for (i, &s) in stages.iter().enumerate() {
            if candidate[i].count() == 0 {
                selected.push(Arc::clone(s));
                continue;
            }
            let Some(out) = variant(s, &bases[i], candidate[i], pair.finalize().as_bytes(), i) else {
                failed[i] = true;
                break;
            };
            selected.push(out);
        }
        if selected.len() == stages.len() {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    TRYING.set(false)
                }
            }
            TRYING.set(true);
            let _reset = Reset;
            return build(&selected);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_v1_fingerprint() {
        assert_eq!(
            legacy_pass().to_hex().as_str(),
            if include_str!("../pipeline.rs").contains("\r\n") {
                "132debd2d2b73f6eed995268295d82ad271b02f9d297ac87bd41eb5322460754"
            } else {
                "2ebcfeb20d3a289478bd2821699bcedeba3cfb8d6bbb940eb7219c3ad381c42b"
            }
        );
    }
    #[test]
    fn pair_fits_actual_shared_budget() {
        let x = |cost, bundle| Choice {
            cost,
            bundle,
            ..Default::default()
        };
        let a = [x(28, 0), x(37, 3)];
        let b = [x(26, 0), x(25, 2)];
        assert_eq!(pairs(&a, &b)[0], [a[1], b[1]]);
        assert_eq!(pairs(&a, &[x(27, 0)]).len(), 1);
        assert!(pairs(&a, &[x(28, 0)]).is_empty());
        assert_eq!(
            pairs(&[x(26, 0), x(25, 3)], &[x(35, 0), x(42, 8)]),
            [[x(25, 3), x(35, 0)]]
        );
    }
    fn mixed() -> HostShader {
        let mut s = host::tests::binding_stage(false).translated().host.clone();
        s.stage = HwStage::Cs;
        s.root_srvs.push(emit::SLOT_TABLES);
        s.user_data.push(UserData {
            index: 0,
            slot: 4,
            dword: 0,
            root: RootType::Table,
        });
        s.promoted_table_srvs = vec![(0, 4, 3, 11), (1, 4, 4, 10), (2, 4, 5, 5), (3, 4, 6, 7)];
        s.raw_uav_shift_base = 1;
        s.promoted_bundle = 2;
        s.promoted_table_uavs.push((0, 4, 8, 0x8a));
        s
    }
    #[test]
    fn mixed_preserves_list_and_raw_ordinal() {
        let s = mixed();
        let x = choices(&s, &mut Census::default())[0];
        let (mut out, m) = plan(&s, x).unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(out.root_srvs, s.root_srvs);
        assert_eq!(out.user_data[0], s.user_data[0]);
        assert_eq!(out.promoted_table_srvs, [(0, 4, 3, 11)]);
        assert_eq!(out.raw_uav_shift_base, 1);
        assert_eq!(out.promoted_bundle, 0);
        let decoded = host::InlinePlan::decode(&out).unwrap();
        assert!(decoded.v2);
        assert_eq!(decoded.reads.len(), 3);
        assert!(decoded.views.iter().all(|v| !v.fed));
        out.user_data[1].dword = 3 * 8;
        assert!(host::InlinePlan::decode(&out).is_none());
        out.user_data[1].dword = 4 * 8;
        out.user_data[1].index = 16;
        assert!(host::InlinePlan::decode(&out).is_none());
    }
    #[test]
    fn bounded_partial_keeps_oversize_bundle() {
        let mut s = mixed();
        s.promoted_table_srvs = (0..34).map(|r| (r, 4, r.into(), 7)).collect();
        s.promoted_bundle = 33;
        s.promoted_table_uavs.clear();
        s.raw_uav_shift_base = 0;
        let mut c = Census::default();
        let x = choices(&s, &mut c)[0];
        assert_eq!(x.count(), 1);
        assert_ne!(c.0 & (1 << Reason::Capacity as u32), 0);
        let (out, _) = plan(&s, x).unwrap();
        assert_eq!(out.table_srv_split().1, s.table_srv_split().1);
        s.promoted_table_srvs.pop();
        s.promoted_bundle = 32;
        let x = choices(&s, &mut c)[0];
        assert_eq!(x.count(), 32);
        assert_eq!(plan(&s, x).unwrap().0.promoted_table_srvs, [(0, 4, 0, 7)]);
    }
    #[test]
    fn cache_rejects_wrong_key_and_malformed_payload() {
        let k = CacheKey::for_version("inline", 2, b"variant");
        let s = mixed();
        for n in 0..=100 {
            assert!(decode(&k, &s, &vec![0; n]).is_none());
        }
        let mut body = crate::shader_cache::abi_digest(&s).to_vec();
        body.extend(blake3::keyed_hash(k.as_bytes(), &body).as_bytes());
        assert!(decode(&k, &s, &body).is_none());
    }
    #[test]
    fn shape_and_class() {
        for shape in [5, 7, 10, 0x85, 0x87, 0x8a] {
            assert!(valid_shape(SRV, shape));
            assert_eq!(valid_shape(UAV, shape), shape & 127 != 5);
        }
        for shape in [0, 6, 9, 11, 0x4a] {
            assert!(!valid_shape(SRV, shape))
        }
    }
    #[test]
    #[ignore = "CPU-only native container census and DXIL validation"]
    fn inline_v2_native_corpus() {
        use std::collections::BTreeMap;
        let bytes = std::fs::read(std::env::var_os("LARP_INLINE_TEST_CONTAINERS").unwrap()).unwrap();
        crate::shader_replace::open().unwrap();
        let wave64 = std::env::var_os("LARP_INLINE_TEST_WAVE64").is_some_and(|v| v == "1");
        emit::set_host_nvidia(!wave64);
        emit::set_host_amd(wave64);
        emit::set_host_max_wave(if wave64 { 64 } else { 32 });
        assert_eq!(&bytes[..8], b"VICPSHD1");
        let limit = std::env::var("LARP_INLINE_TEST_LIMIT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(100);
        let mut tail = &bytes[8..];
        let mut counts = BTreeMap::new();
        let mut seen = [0; 4];
        let mut mixed = 0;
        let mut shapes = BTreeMap::new();
        let mut n = 0;
        while !tail.is_empty() {
            let size = u32::from_le_bytes(tail[..4].try_into().unwrap()) as usize;
            let (bytes, rest) = tail[4..].split_at(size);
            tail = rest;
            let Ok(stage) = emit::translation_stage(bytes) else {
                continue;
            };
            let i = match stage {
                HwStage::Cs => 0,
                HwStage::Ps => 1,
                HwStage::Ms => 2,
                HwStage::Vs => 3,
                _ => continue,
            };
            if seen[i] >= limit {
                continue;
            }
            seen[i] += 1;
            let id = blake3::hash(bytes).to_hex();
            let hash = &id[..16];
            let Ok(s) = emit::translate(bytes) else {
                *counts.entry((i, Reason::Translation)).or_insert(0usize) += 1;
                continue;
            };
            let mut c = Census::default();
            let options = choices(&s, &mut c);
            let x = options[0];
            let result = (|| {
                exclude(
                    bytes,
                    hash,
                    crate::shader_replace::stage_name(stage).unwrap(),
                    &s,
                    &mut c,
                )?;
                if stage != HwStage::Cs {
                    let container = Container::parse(bytes).unwrap();
                    let programs =
                        larp_shader::native_programs(container.part(FourCC::DXIL).unwrap().data).unwrap();
                    let t = super::super::native_half(s.clone(), programs);
                    if t.stores || t.stores_by_address || t.stores_images {
                        return Err(Reason::Special);
                    }
                }
                if x.count() == 0 {
                    return Err(if c.0 & (1 << Reason::NoTarget as u32) != 0 {
                        Reason::NoTarget
                    } else if s.user_data.is_empty() {
                        Reason::NoUserBuffer
                    } else if c.0 & (1 << Reason::Shape as u32) != 0 {
                        Reason::Shape
                    } else {
                        Reason::Root
                    });
                }
                let out = derive(bytes, &s, x, &[0; 32], None)?;
                assert_eq!(out.root_srvs, s.root_srvs);
                assert_eq!(out.root_dwords(), x.cost);
                let original = Container::parse(&s.dxil).unwrap();
                let derived = Container::parse(&out.dxil).unwrap();
                for signature in [FourCC::ISG1, FourCC::OSG1, FourCC::PSG1] {
                    assert_eq!(
                        original.part(signature).map(|p| p.data),
                        derived.part(signature).map(|p| p.data)
                    );
                }
                let (abi, moves) = plan(&s, x).unwrap();
                let key = cache_key(bytes, &s, &abi, &moves, &[0; 32]);
                let mut body = crate::shader_cache::abi_digest(&out).to_vec();
                body.extend(&out.dxil);
                body.extend(blake3::keyed_hash(key.as_bytes(), &body).as_bytes());
                assert_eq!(decode(&key, &abi, &body).as_deref(), Some(out.dxil.as_slice()));
                let other = cache_key(bytes, &s, &abi, &moves, &[1; 32]);
                assert!(decode(&other, &abi, &body).is_none());
                body[32] ^= 1;
                assert!(decode(&key, &abi, &body).is_none());
                if stage == HwStage::Cs && compute() && !inline_cs::enabled() {
                    assert_eq!(
                        super::super::shader_for_preparation(bytes, hash, Ok(s.clone())).unwrap(),
                        out
                    );
                    let mut live = s.clone();
                    assert!(!super::super::replace(bytes, hash, "compute", &mut live, false).unwrap());
                    assert_eq!(live, out);
                }
                if matches!(stage, HwStage::Vs | HwStage::Ms) && graphics() {
                    let live = super::super::shader(crate::shader_replace::stage_name(stage).unwrap(), bytes);
                    // Seed the precise translation under test. A lazy live
                    // translation would probe adapter limits and change the
                    // emission profile in the middle of a CPU-only run.
                    if live.translated.get().is_none() {
                        let c = Container::parse(bytes).unwrap();
                        let programs = larp_shader::native_programs(c.part(FourCC::DXIL).unwrap().data).unwrap();
                        let mut t = super::super::native_half(s.clone(), programs);
                        t.store_dxil();
                        assert!(live.translated.set(Some(t)).is_ok());
                    }
                    let mut attempts = 0;
                    let failed: Option<()> = try_pair(std::slice::from_ref(&live), |selected| {
                        attempts += 1;
                        assert!(trying_pair());
                        let stage = &selected[0];
                        assert!(!Arc::ptr_eq(stage, &live));
                        let plan = stage.translated().unwrap().plan();
                        assert!(plan.inline.as_ref().is_some_and(|p| p.v2));
                        assert_eq!(plan.lists, s.root_srvs.contains(&emit::SLOT_TABLES));
                        // The base cache can only reload the unmodified program.
                        assert!(
                            stage
                                .shed_dxil_if_safe_with(false, true, &|_, _| Some(s.dxil.clone()))
                                .is_none()
                        );
                        assert!(stage.dxil_bytes(false, false).unwrap().as_ref() == out.dxil, "{hash}");
                        None
                    });
                    assert!(failed.is_none() && attempts == 1 && !trying_pair());
                    assert!(live.translated().unwrap().plan().inline.is_none());
                    assert!(live.dxil_bytes(false, false).unwrap().as_ref() == s.dxil, "{hash}");
                }
                mixed += usize::from(s.root_srvs.contains(&emit::SLOT_TABLES));
                for v in host::InlinePlan::decode(&out).unwrap().views.iter() {
                    *shapes
                        .entry((i, v.kind == larp_shader::ResourceType::Uav, v.shape & 127))
                        .or_insert(0usize) += 1;
                }
                n += 1;
                Ok(Reason::Selected)
            })();
            let r = result.unwrap_or_else(|e| {
                c.mark(e);
                e
            });
            *counts.entry((i, r)).or_insert(0usize) += 1;
            if std::env::var_os("LARP_INLINE_TEST_VERBOSE").is_some() {
                println!(
                    "{stage:?} {hash} {r:?} bits={:x} old={} lists={} proposal={x:?}",
                    c.0,
                    s.root_dwords(),
                    s.root_srvs.contains(&emit::SLOT_TABLES)
                )
            }
        }
        println!("wave64={wave64} CS PS MS VS {seen:?} validated={n} mixed={mixed} {counts:?} {shapes:?}");
        assert!(n > 0);
        assert!(!counts.keys().any(|(_, r)| *r == Reason::Validation));
    }
}
