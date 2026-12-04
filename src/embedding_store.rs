//! embedding 记录库：追加日志 + 内存索引，向量以 fp16 落盘。
//!
//! 日志按记录追加，内存里只保留路径与定位信息，向量留在磁盘上按需读取，
//! 因此顺序扫描全库时不会把十万条向量一次性堆进内存。

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use half::f16;
use md5::{Digest, Md5};

use crate::embedding::EMBED_DIM;

/// 记录帧魔数：用于确认帧边界合法。
const FRAME_MAGIC: u32 = 0x5048_4531;
/// 负载格式版本。
const PAYLOAD_VERSION: u16 = 1;
/// 日志文件名。
const LOG_NAME: &str = "embeddings.bin";
/// 存储子目录名。
const STORE_DIR_NAME: &str = "embeddings";
/// 元数据头部长度：版本、维度与路径长度共 8 字节。
const META_HEAD: usize = 8;
/// 元数据尾部长度：路径之外的字段共 40 字节。
const META_TAIL: usize = 40;
/// 帧头长度：魔数与负载长度共 8 字节。
const FRAME_HEAD: u64 = 8;
/// 帧尾长度：校验和 4 字节。
const FRAME_TAIL: u64 = 4;
/// 垃圾数据达到该字节数就重写日志。
const COMPACT_MIN_GARBAGE: u64 = 4 * 1024 * 1024;

/// 一条 embedding 记录：图片元数据 + 已 L2 归一化的向量。
#[derive(Clone, Debug)]
pub struct EmbeddingRecord {
    /// 原图路径。
    pub path: PathBuf,
    /// 原图字节大小。
    pub file_size: u64,
    /// 原图宽。
    pub width: u32,
    /// 原图高。
    pub height: u32,
    /// 原图 MD5。
    pub md5: [u8; 16],
    /// 入库时间（毫秒）。
    pub created_ms: u64,
    /// 已 L2 归一化的向量。
    pub vector: Vec<f32>,
}

/// 内存索引里的一条记录：向量留在磁盘，这里只放定位信息。
struct Slot {
    /// 原图路径。
    path: PathBuf,
    /// 帧在日志中的起点。
    offset: u64,
    /// 负载长度。
    payload_len: u32,
    /// 入库时间。
    created_ms: u64,
    /// 原图字节大小。
    file_size: u64,
    /// 原图 MD5。
    md5: [u8; 16],
    /// 原图宽。
    width: u32,
    /// 原图高。
    height: u32,
    /// 入库序号：越小越早，淘汰时按它排序。
    seq: u64,
}

/// embedding 记录库：顺序扫描的日志 + 常驻内存的路径索引。
pub struct EmbeddingStore {
    /// 存储目录。
    dir: PathBuf,
    /// 日志文件路径。
    log_path: PathBuf,
    /// 记录数上限。
    cap: usize,
    /// 全部槽位（含已失效的），下标稳定。
    slots: Vec<Slot>,
    /// 路径 → 槽位下标。
    index: HashMap<PathBuf, usize>,
    /// 有效记录的入库序号 → 槽位下标，用于按最早优先淘汰。
    live: BTreeMap<u64, usize>,
    /// 下一个入库序号。
    next_seq: u64,
    /// 日志中已失效的字节数。
    garbage: u64,
    /// 日志总字节数。
    log_len: u64,
}

impl EmbeddingStore {
    /// 打开（或新建）存储目录，并按上限重建内存索引。
    pub fn open(dir: PathBuf, cap: usize) -> Result<Self, String> {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("创建存储目录失败（{}）：{e}", dir.display()))?;
        let mut store = Self {
            log_path: dir.join(LOG_NAME),
            dir,
            cap: cap.max(1),
            slots: Vec::new(),
            index: HashMap::new(),
            live: BTreeMap::new(),
            next_seq: 0,
            garbage: 0,
            log_len: 0,
        };
        store.rebuild_index()?;
        store.evict_over_cap();
        store.maybe_compact()?;
        Ok(store)
    }

    /// 存储目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 有效记录数。
    pub fn len(&self) -> usize {
        self.live.len()
    }

    /// 是否没有有效记录。
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// 调整记录数上限：超出时立即按最早入库优先淘汰。
    pub fn set_cap(&mut self, cap: usize) -> Result<(), String> {
        self.cap = cap.max(1);
        self.evict_over_cap();
        self.maybe_compact()
    }

    /// 库里是否已有该路径的记录。
    pub fn contains_path(&self, path: &Path) -> bool {
        self.index.contains_key(path)
    }

    /// 按路径取记录：命中时从磁盘读回向量。
    pub fn find_by_path(&self, path: &Path) -> Option<EmbeddingRecord> {
        let slot = self.slots.get(*self.index.get(path)?)?;
        let mut file = File::open(&self.log_path).ok()?;
        file.seek(SeekFrom::Start(slot.offset + FRAME_HEAD)).ok()?;
        let mut payload = vec![0u8; slot.payload_len as usize];
        file.read_exact(&mut payload).ok()?;
        let mut checksum = [0u8; 4];
        file.read_exact(&mut checksum).ok()?;
        if fnv1a(&payload) != u32::from_le_bytes(checksum) {
            eprintln!(
                "[embed] 记录校验失败，视为无效: {}",
                slot.path.display()
            );
            return None;
        }
        decode_payload(&payload).ok()
    }

    /// 写入一条记录：同路径的旧记录作废，超出上限时淘汰最早的。
    pub fn insert(&mut self, record: EmbeddingRecord) -> Result<(), String> {
        let payload = encode_payload(&record)?;
        let mut frame = Vec::with_capacity(FRAME_HEAD as usize + payload.len() + 4);
        frame.extend_from_slice(&FRAME_MAGIC.to_le_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);
        frame.extend_from_slice(&fnv1a(&payload).to_le_bytes());
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .map_err(|e| format!("打开日志文件失败（{}）：{e}", self.log_path.display()))?;
        file.write_all(&frame)
            .map_err(|e| format!("写入记录失败（{}）：{e}", self.log_path.display()))?;
        file.flush()
            .map_err(|e| format!("刷新记录失败（{}）：{e}", self.log_path.display()))?;
        let offset = self.log_len;
        self.log_len += frame.len() as u64;
        // 同路径的旧记录作废：新记录顶替它。
        if let Some(old) = self.index.get(&record.path).copied()
            && let Some(old_slot) = self.slots.get_mut(old)
        {
            self.garbage += FRAME_HEAD + old_slot.payload_len as u64 + FRAME_TAIL;
            self.live.remove(&old_slot.seq);
            old_slot.seq = u64::MAX;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let index = self.slots.len();
        self.slots.push(Slot {
            path: record.path.clone(),
            offset,
            payload_len: payload.len() as u32,
            created_ms: record.created_ms,
            file_size: record.file_size,
            md5: record.md5,
            width: record.width,
            height: record.height,
            seq,
        });
        self.index.insert(record.path, index);
        self.live.insert(seq, index);
        self.evict_over_cap();
        self.maybe_compact()
    }

    /// 删除一条记录：返回是否确实删掉了。
    pub fn remove(&mut self, path: &Path) -> Result<bool, String> {
        let Some(index) = self.index.get(path).copied() else {
            return Ok(false);
        };
        let Some(slot) = self.slots.get_mut(index) else {
            return Ok(false);
        };
        self.garbage += FRAME_HEAD + slot.payload_len as u64 + FRAME_TAIL;
        self.live.remove(&slot.seq);
        self.index.remove(path);
        self.maybe_compact()?;
        Ok(true)
    }

    /// 清空记录库：删除日志与临时文件后重建空日志，返回被清除的记录数。
    pub fn clear(&mut self) -> Result<usize, String> {
        let removed = self.live.len();
        for path in [self.log_path.clone(), self.log_path.with_extension("bin.tmp")] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(format!("删除缓存文件失败（{}）：{err}", path.display()));
                }
            }
        }
        File::create(&self.log_path)
            .map_err(|e| format!("重建日志文件失败（{}）：{e}", self.log_path.display()))?;
        self.slots.clear();
        self.index.clear();
        self.live.clear();
        self.next_seq = 0;
        self.garbage = 0;
        self.log_len = 0;
        eprintln!("[embed] 已清除 {removed} 条记录，日志重建为空文件");
        Ok(removed)
    }

    /// 顺序扫描全库：逐条读出记录，回调返回 false 可提前结束。
    ///
    /// 同一时刻只有一条记录在内存里，向量不会整库驻留。
    pub fn for_each_record(&self, mut f: impl FnMut(EmbeddingRecord) -> bool) -> Result<(), String> {
        let mut file = File::open(&self.log_path)
            .map_err(|e| format!("打开日志文件失败（{}）：{e}", self.log_path.display()))?;
        let mut offset = 0u64;
        while offset < self.log_len {
            let Some(meta) = read_meta(&mut file, offset)? else {
                break;
            };
            let live = self
                .index
                .get(&meta.path)
                .is_some_and(|index| self.slots[*index].offset == offset);
            if live {
                let mut payload = vec![0u8; meta.payload_len as usize];
                file.seek(SeekFrom::Start(offset + FRAME_HEAD)).ok();
                file.read_exact(&mut payload).map_err(|e| {
                    format!("读取记录失败（{}）：{e}", self.log_path.display())
                })?;
                let mut checksum = [0u8; 4];
                file.read_exact(&mut checksum).map_err(|e| {
                    format!("读取校验和失败（{}）：{e}", self.log_path.display())
                })?;
                if fnv1a(&payload) != u32::from_le_bytes(checksum) {
                    eprintln!("[embed] 记录校验失败，跳过: {}", meta.path.display());
                } else if let Ok(record) = decode_payload(&payload)
                    && !f(record)
                {
                    break;
                }
            }
            offset += FRAME_HEAD + meta.payload_len as u64 + FRAME_TAIL;
        }
        Ok(())
    }

    /// 顺序扫描日志重建索引：同路径的后写记录覆盖先写记录。
    fn rebuild_index(&mut self) -> Result<(), String> {
        let mut file = match File::open(&self.log_path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                File::create(&self.log_path)
                    .map_err(|e| format!("创建日志文件失败（{}）：{e}", self.log_path.display()))?;
                return Ok(());
            }
            Err(err) => {
                return Err(format!(
                    "打开日志文件失败（{}）：{err}",
                    self.log_path.display()
                ));
            }
        };
        let mut offset = 0u64;
        loop {
            let Some(meta) = read_meta(&mut file, offset)? else {
                break;
            };
            let seq = self.next_seq;
            self.next_seq += 1;
            // 同路径的旧记录作废。
            if let Some(old) = self.index.get(&meta.path).copied()
                && let Some(old_slot) = self.slots.get_mut(old)
            {
                self.garbage += FRAME_HEAD + old_slot.payload_len as u64 + FRAME_TAIL;
                self.live.remove(&old_slot.seq);
                old_slot.seq = u64::MAX;
            }
            let index = self.slots.len();
            self.slots.push(Slot {
                path: meta.path.clone(),
                offset,
                payload_len: meta.payload_len,
                created_ms: meta.created_ms,
                file_size: meta.file_size,
                md5: meta.md5,
                width: meta.width,
                height: meta.height,
                seq,
            });
            self.index.insert(meta.path, index);
            self.live.insert(seq, index);
            offset += FRAME_HEAD + meta.payload_len as u64 + FRAME_TAIL;
        }
        self.log_len = offset;
        if self.log_len > 0 {
            eprintln!(
                "[embed] 记录库已打开：{} 条记录，日志 {} 字节",
                self.live.len(),
                self.log_len
            );
        }
        Ok(())
    }

    /// 超出上限时按最早入库优先淘汰。
    fn evict_over_cap(&mut self) {
        while self.live.len() > self.cap {
            let Some((&seq, &index)) = self.live.iter().next() else {
                break;
            };
            let Some(slot) = self.slots.get_mut(index) else {
                self.live.remove(&seq);
                continue;
            };
            self.garbage += FRAME_HEAD + slot.payload_len as u64 + FRAME_TAIL;
            eprintln!(
                "[embed] 超出容量上限，淘汰最早记录: {}",
                slot.path.display()
            );
            if self.index.get(&slot.path) == Some(&index) {
                self.index.remove(&slot.path);
            }
            self.live.remove(&seq);
            slot.seq = u64::MAX;
        }
    }

    /// 垃圾数据过多时重写日志：只保留有效记录。
    fn maybe_compact(&mut self) -> Result<(), String> {
        if self.garbage == 0 {
            return Ok(());
        }
        let live_bytes = self.log_len.saturating_sub(self.garbage);
        if self.garbage < live_bytes && self.garbage < COMPACT_MIN_GARBAGE {
            return Ok(());
        }
        self.compact()
    }

    /// 重写日志：临时文件写完后原子替换原文件。
    fn compact(&mut self) -> Result<(), String> {
        let tmp_path = self.log_path.with_extension("bin.tmp");
        let mut source = File::open(&self.log_path)
            .map_err(|e| format!("打开日志文件失败（{}）：{e}", self.log_path.display()))?;
        let mut target = File::create(&tmp_path)
            .map_err(|e| format!("创建临时日志失败（{}）：{e}", tmp_path.display()))?;
        let mut new_offsets: Vec<(usize, u64, u32)> = Vec::new();
        let mut written = 0u64;
        let order: Vec<usize> = self.live.values().copied().collect();
        for index in order {
            let Some(slot) = self.slots.get(index) else {
                continue;
            };
            source.seek(SeekFrom::Start(slot.offset + FRAME_HEAD)).ok();
            let mut payload = vec![0u8; slot.payload_len as usize];
            if source.read_exact(&mut payload).is_err() {
                continue;
            }
            let mut frame = Vec::with_capacity(payload.len() + 12);
            frame.extend_from_slice(&FRAME_MAGIC.to_le_bytes());
            frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            frame.extend_from_slice(&payload);
            frame.extend_from_slice(&fnv1a(&payload).to_le_bytes());
            target.write_all(&frame).map_err(|e| {
                format!("写临时日志失败（{}）：{e}", tmp_path.display())
            })?;
            new_offsets.push((index, written, payload.len() as u32));
            written += frame.len() as u64;
        }
        target
            .flush()
            .map_err(|e| format!("刷新临时日志失败（{}）：{e}", tmp_path.display()))?;
        drop(target);
        drop(source);
        std::fs::rename(&tmp_path, &self.log_path).map_err(|e| {
            format!(
                "替换日志文件失败（{} → {}）：{e}",
                tmp_path.display(),
                self.log_path.display()
            )
        })?;
        for (index, offset, payload_len) in new_offsets {
            if let Some(slot) = self.slots.get_mut(index) {
                slot.offset = offset;
                slot.payload_len = payload_len;
            }
        }
        eprintln!(
            "[embed] 日志已重写：{} 条记录，{} 字节（清理 {} 字节）",
            self.live.len(),
            written,
            self.garbage
        );
        self.log_len = written;
        self.garbage = 0;
        Ok(())
    }
}

/// 只读扫描记录库：按帧顺序读出记录，不重建索引也不写盘。
///
/// 供相似度查找的后台线程使用：界面线程可能同时在写库，
/// 这里只读日志文件，既不会触发压缩重写，也不会读到半条记录
/// （校验和不通过的帧会被跳过）。
/// 同一路径出现多帧时以最后一帧为准，与内存索引的语义一致。
pub fn scan_records(dir: &Path, mut f: impl FnMut(EmbeddingRecord) -> bool) -> Result<(), String> {
    let log_path = dir.join(LOG_NAME);
    let mut file = File::open(&log_path)
        .map_err(|e| format!("打开日志文件失败（{}）：{e}", log_path.display()))?;
    // 第一遍：记下每个路径对应的最后一帧位置，同路径的旧帧作废。
    let mut live: HashMap<PathBuf, u64> = HashMap::new();
    let mut offset = 0u64;
    while let Some(meta) = read_meta(&mut file, offset)? {
        live.insert(meta.path, offset);
        offset += FRAME_HEAD + meta.payload_len as u64 + FRAME_TAIL;
    }
    // 第二遍：只读出有效帧的向量，一次一条。
    let mut offset = 0u64;
    while let Some(meta) = read_meta(&mut file, offset)? {
        let is_live = live.get(&meta.path) == Some(&offset);
        offset += FRAME_HEAD + meta.payload_len as u64 + FRAME_TAIL;
        if !is_live {
            continue;
        }
        file.seek(SeekFrom::Start(offset - meta.payload_len as u64 - FRAME_TAIL)).ok();
        let mut payload = vec![0u8; meta.payload_len as usize];
        if file.read_exact(&mut payload).is_err() {
            continue;
        }
        let mut checksum = [0u8; 4];
        if file.read_exact(&mut checksum).is_err() {
            continue;
        }
        if fnv1a(&payload) != u32::from_le_bytes(checksum) {
            eprintln!("[embed] 记录校验失败，跳过: {}", meta.path.display());
            continue;
        }
        if let Ok(record) = decode_payload(&payload)
            && !f(record)
        {
            break;
        }
    }
    Ok(())
}

/// 记录是否仍与磁盘上的原图一致：先比文件大小，再比 MD5。
pub fn record_matches_file(record: &EmbeddingRecord) -> bool {
    let Ok(meta) = std::fs::metadata(&record.path) else {
        return false;
    };
    if meta.len() != record.file_size {
        return false;
    }
    match file_md5(&record.path) {
        Ok(md5) => md5 == record.md5,
        Err(_) => false,
    }
}

/// 计算文件 MD5：大文件按块读取，不一次性读进内存。
pub fn file_md5(path: &Path) -> Result<[u8; 16], String> {
    let mut file =
        File::open(path).map_err(|e| format!("打开文件失败（{}）：{e}", path.display()))?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取文件失败（{}）：{e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&digest);
    Ok(md5)
}

/// 默认存储目录：%LOCALAPPDATA%\photo-viewer\embeddings。
pub fn default_store_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("photo-viewer").join(STORE_DIR_NAME)
}

/// 写入权限预检：在目录里建一个小文件再删掉，失败即没有写权限。
pub fn ensure_writable(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("无法创建目录（{}）：{e}", dir.display()))?;
    let probe = dir.join(".write_probe");
    std::fs::write(&probe, b"probe")
        .map_err(|e| format!("目录不可写（{}）：{e}", dir.display()))?;
    std::fs::remove_file(&probe)
        .map_err(|e| format!("无法清理探测文件（{}）：{e}", probe.display()))?;
    Ok(())
}

/// 当前时间戳（毫秒）。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 帧里的元数据：路径与图片信息，向量不在其中。
struct Meta {
    /// 原图路径。
    path: PathBuf,
    /// 负载长度。
    payload_len: u32,
    /// 原图字节大小。
    file_size: u64,
    /// 原图宽。
    width: u32,
    /// 原图高。
    height: u32,
    /// 原图 MD5。
    md5: [u8; 16],
    /// 入库时间。
    created_ms: u64,
}

/// 读一帧的元数据：帧不完整时返回 None。
fn read_meta(file: &mut File, offset: u64) -> Result<Option<Meta>, String> {
    file.seek(SeekFrom::Start(offset)).ok();
    let mut head = [0u8; 8];
    if file.read_exact(&mut head).is_err() {
        return Ok(None);
    }
    let magic = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let payload_len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
    if magic != FRAME_MAGIC || payload_len < (META_HEAD + META_TAIL) as u32 {
        return Ok(None);
    }
    let mut prefix = [0u8; META_HEAD];
    if file.read_exact(&mut prefix).is_err() {
        return Ok(None);
    }
    let version = u16::from_le_bytes([prefix[0], prefix[1]]);
    let dim = u16::from_le_bytes([prefix[2], prefix[3]]) as usize;
    let path_len =
        u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]) as usize;
    if version != PAYLOAD_VERSION || dim != EMBED_DIM {
        return Ok(None);
    }
    let mut path_bytes = vec![0u8; path_len];
    if file.read_exact(&mut path_bytes).is_err() {
        return Ok(None);
    }
    let mut tail = [0u8; META_TAIL];
    if file.read_exact(&mut tail).is_err() {
        return Ok(None);
    }
    let mut pos = 0usize;
    let file_size = u64::from_le_bytes(tail[pos..pos + 8].try_into().expect("长度足够"));
    pos += 8;
    let width = u32::from_le_bytes(tail[pos..pos + 4].try_into().expect("长度足够"));
    pos += 4;
    let height = u32::from_le_bytes(tail[pos..pos + 4].try_into().expect("长度足够"));
    pos += 4;
    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&tail[pos..pos + 16]);
    pos += 16;
    let created_ms = u64::from_le_bytes(tail[pos..pos + 8].try_into().expect("长度足够"));
    Ok(Some(Meta {
        path: PathBuf::from(String::from_utf8_lossy(&path_bytes).into_owned()),
        payload_len,
        file_size,
        width,
        height,
        md5,
        created_ms,
    }))
}

/// 把记录编码成负载：元数据在前，向量（fp16）在后。
fn encode_payload(record: &EmbeddingRecord) -> Result<Vec<u8>, String> {
    if record.vector.len() != EMBED_DIM {
        return Err(format!(
            "向量长度应为 {EMBED_DIM}，实际 {}",
            record.vector.len()
        ));
    }
    let path = record.path.to_string_lossy();
    let path_bytes = path.as_bytes();
    let mut out = Vec::with_capacity(
        META_HEAD + path_bytes.len() + META_TAIL + EMBED_DIM * 2,
    );
    out.extend_from_slice(&PAYLOAD_VERSION.to_le_bytes());
    out.extend_from_slice(&(EMBED_DIM as u16).to_le_bytes());
    out.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(path_bytes);
    out.extend_from_slice(&record.file_size.to_le_bytes());
    out.extend_from_slice(&record.width.to_le_bytes());
    out.extend_from_slice(&record.height.to_le_bytes());
    out.extend_from_slice(&record.md5);
    out.extend_from_slice(&record.created_ms.to_le_bytes());
    for value in &record.vector {
        out.extend_from_slice(&f16::from_f32(*value).to_bits().to_le_bytes());
    }
    Ok(out)
}

/// 解析负载：还原元数据与向量。
fn decode_payload(payload: &[u8]) -> Result<EmbeddingRecord, String> {
    if payload.len() < META_HEAD + META_TAIL {
        return Err("负载长度不足".to_string());
    }
    let version = u16::from_le_bytes([payload[0], payload[1]]);
    if version != PAYLOAD_VERSION {
        return Err(format!("负载版本不支持：{version}"));
    }
    let dim = u16::from_le_bytes([payload[2], payload[3]]) as usize;
    let path_len =
        u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
    let meta_len = META_HEAD + path_len + META_TAIL;
    if dim != EMBED_DIM || payload.len() < meta_len + dim * 2 {
        return Err("负载长度不足".to_string());
    }
    let path = PathBuf::from(
        String::from_utf8_lossy(&payload[META_HEAD..META_HEAD + path_len]).into_owned(),
    );
    let mut pos = META_HEAD + path_len;
    let file_size = u64::from_le_bytes(payload[pos..pos + 8].try_into().expect("长度足够"));
    pos += 8;
    let width = u32::from_le_bytes(payload[pos..pos + 4].try_into().expect("长度足够"));
    pos += 4;
    let height = u32::from_le_bytes(payload[pos..pos + 4].try_into().expect("长度足够"));
    pos += 4;
    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&payload[pos..pos + 16]);
    pos += 16;
    let created_ms = u64::from_le_bytes(payload[pos..pos + 8].try_into().expect("长度足够"));
    pos += 8;
    let mut vector = Vec::with_capacity(dim);
    for chunk in payload[pos..pos + dim * 2].chunks_exact(2) {
        vector.push(f16::from_bits(u16::from_le_bytes([chunk[0], chunk[1]])).to_f32());
    }
    Ok(EmbeddingRecord {
        path,
        file_size,
        width,
        height,
        md5,
        created_ms,
        vector,
    })
}

/// 负载校验和：FNV-1a 32 位，用来发现半截记录。
fn fnv1a(data: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in data {
        hash ^= *byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用存储目录：每次测试独立，避免互相干扰。
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 造一条测试记录：向量是固定的单位向量。
    fn record(path: &Path, seed: f32) -> EmbeddingRecord {
        let mut vector = vec![0.0f32; EMBED_DIM];
        vector[0] = seed;
        vector[1] = (1.0 - seed * seed).max(0.0).sqrt();
        EmbeddingRecord {
            path: path.to_path_buf(),
            file_size: 128,
            width: 64,
            height: 32,
            md5: [seed as u8; 16],
            created_ms: now_ms(),
            vector,
        }
    }

    /// 写入后再读回，字段与向量都应一致。
    #[test]
    fn record_round_trips_through_store() {
        let dir = temp_dir("photo-viewer-store-roundtrip");
        let mut store = EmbeddingStore::open(dir.clone(), 100).unwrap();
        let path = dir.join("a.png");
        let mut rec = record(&path, 0.5);
        rec.vector[2] = 0.25;
        store.insert(rec).unwrap();

        assert_eq!(store.len(), 1);
        assert!(store.contains_path(&path));
        let loaded = store.find_by_path(&path).unwrap();
        assert_eq!(loaded.path, path);
        assert_eq!(loaded.file_size, 128);
        assert_eq!((loaded.width, loaded.height), (64, 32));
        assert_eq!(loaded.md5, [0.5f32 as u8; 16]);
        assert_eq!(loaded.vector.len(), EMBED_DIM);
        // fp16 存回，读出的值与原值只差在精度范围内。
        assert!((loaded.vector[2] - 0.25).abs() < 1e-3);

        // 流式遍历也要能拿到这条记录。
        let mut seen = 0;
        store
            .for_each_record(|rec| {
                seen += 1;
                assert_eq!(rec.path, path);
                true
            })
            .unwrap();
        assert_eq!(seen, 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 超出上限时按最早入库优先淘汰。
    #[test]
    fn cap_evicts_oldest_records() {
        let dir = temp_dir("photo-viewer-store-cap");
        let mut store = EmbeddingStore::open(dir.clone(), 3).unwrap();
        for i in 0..5 {
            let path = dir.join(format!("{i}.png"));
            let mut rec = record(&path, i as f32 / 5.0);
            rec.created_ms = 1000 + i as u64;
            store.insert(rec).unwrap();
        }
        assert_eq!(store.len(), 3);
        assert!(!store.contains_path(&dir.join("0.png")), "最早的应被淘汰");
        assert!(!store.contains_path(&dir.join("1.png")), "次早的应被淘汰");
        assert!(store.contains_path(&dir.join("4.png")), "最新的应保留");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 调小上限要立刻生效，按最早优先淘汰。
    #[test]
    fn shrinking_cap_evicts_immediately() {
        let dir = temp_dir("photo-viewer-store-shrink");
        let mut store = EmbeddingStore::open(dir.clone(), 10).unwrap();
        for i in 0..5 {
            let path = dir.join(format!("{i}.png"));
            let mut rec = record(&path, i as f32 / 5.0);
            rec.created_ms = 1000 + i as u64;
            store.insert(rec).unwrap();
        }
        assert_eq!(store.len(), 5);
        store.set_cap(2).unwrap();
        assert_eq!(store.len(), 2);
        assert!(store.contains_path(&dir.join("4.png")));
        assert!(!store.contains_path(&dir.join("0.png")));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 同一路径重复计算应覆盖旧记录，记录数不增加。
    #[test]
    fn same_path_overwrites_record() {
        let dir = temp_dir("photo-viewer-store-overwrite");
        let mut store = EmbeddingStore::open(dir.clone(), 10).unwrap();
        let path = dir.join("a.png");
        let mut first = record(&path, 0.25);
        first.created_ms = 1000;
        store.insert(first).unwrap();
        let mut second = record(&path, 0.75);
        second.created_ms = 2000;
        second.vector[3] = 0.5;
        store.insert(second).unwrap();

        assert_eq!(store.len(), 1, "同路径覆盖后仍只有一条记录");
        let loaded = store.find_by_path(&path).unwrap();
        assert_eq!(loaded.created_ms, 2000, "覆盖后入库时间应刷新");
        assert!((loaded.vector[3] - 0.5).abs() < 1e-3, "覆盖后应是新向量");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 删除记录后库里不再有它。
    #[test]
    fn remove_deletes_record() {
        let dir = temp_dir("photo-viewer-store-remove");
        let mut store = EmbeddingStore::open(dir.clone(), 10).unwrap();
        let path = dir.join("a.png");
        store.insert(record(&path, 0.5)).unwrap();
        assert!(store.remove(&path).unwrap(), "存在的记录应删得掉");
        assert!(!store.remove(&path).unwrap(), "重复删除应返回 false");
        assert_eq!(store.len(), 0);
        assert!(!store.contains_path(&path));
        assert!(store.find_by_path(&path).is_none());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 重新打开存储目录后记录仍在，说明日志能完整读回。
    #[test]
    fn store_reopens_from_log() {
        let dir = temp_dir("photo-viewer-store-reopen");
        let path = dir.join("a.png");
        {
            let mut store = EmbeddingStore::open(dir.clone(), 10).unwrap();
            store.insert(record(&path, 0.5)).unwrap();
        }
        let store = EmbeddingStore::open(dir.clone(), 10).unwrap();
        assert_eq!(store.len(), 1);
        assert!(store.contains_path(&path));
        assert!(store.find_by_path(&path).is_some());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 清空后库内应为空，日志文件被重建，重新打开也读不到旧记录。
    #[test]
    fn clear_removes_all_records() {
        let dir = temp_dir("photo-viewer-store-clear");
        let mut store = EmbeddingStore::open(dir.clone(), 10).unwrap();
        for i in 0..3 {
            store
                .insert(record(&dir.join(format!("{i}.png")), 0.5))
                .unwrap();
        }
        assert_eq!(store.len(), 3);

        let removed = store.clear().unwrap();
        assert_eq!(removed, 3, "应报告清除了 3 条记录");
        assert_eq!(store.len(), 0);
        assert!(store.is_empty());
        for i in 0..3 {
            let path = dir.join(format!("{i}.png"));
            assert!(!store.contains_path(&path));
            assert!(store.find_by_path(&path).is_none());
        }

        // 清空后仍可继续写入，且重新打开不会读回旧记录。
        let path = dir.join("new.png");
        store.insert(record(&path, 0.25)).unwrap();
        assert_eq!(store.len(), 1);
        drop(store);
        let reopened = EmbeddingStore::open(dir.clone(), 10).unwrap();
        assert_eq!(reopened.len(), 1, "重新打开应只有清空后写入的那条");
        assert!(reopened.contains_path(&path));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 文件大小或内容变了，记录就应判为失效。
    #[test]
    fn record_matches_file_detects_changes() {
        let dir = temp_dir("photo-viewer-store-match");
        let path = dir.join("a.png");
        std::fs::write(&path, b"hello").unwrap();
        let mut rec = record(&path, 0.5);
        rec.file_size = 5;
        rec.md5 = file_md5(&path).unwrap();
        assert!(record_matches_file(&rec), "文件没变时记录应有效");

        // 改内容但不改大小：靠 MD5 判定失效。
        std::fs::write(&path, b"world").unwrap();
        assert!(!record_matches_file(&rec), "内容变了应判失效");

        // 改大小：直接按大小判定失效。
        std::fs::write(&path, b"hello!").unwrap();
        let mut rec2 = rec.clone();        rec2.file_size = 6;
        rec2.md5 = file_md5(&path).unwrap();
        assert!(record_matches_file(&rec2));
        let mut rec3 = rec2.clone();
        rec3.file_size = 5;
        assert!(!record_matches_file(&rec3), "大小不符应判失效");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// MD5 要与已知值一致。
    #[test]
    fn file_md5_matches_known_digest() {
        let dir = temp_dir("photo-viewer-store-md5");
        let path = dir.join("a.bin");
        std::fs::write(&path, b"abc").unwrap();
        let md5 = file_md5(&path).unwrap();
        let hex: String = md5.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "900150983cd24fb0d6963f7d28e17f72");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 目录不可用时权限预检要报错。
    #[test]
    fn ensure_writable_fails_for_unusable_dir() {
        let dir = temp_dir("photo-viewer-store-perm");
        assert!(ensure_writable(&dir).is_ok(), "可写目录应通过预检");

        // 用一个已存在的文件冒充目录：建目录必然失败。
        let file = dir.join("not_a_dir");
        std::fs::write(&file, b"x").unwrap();
        let err = ensure_writable(&file).unwrap_err();
        assert!(err.contains("无法创建目录"), "应报告目录不可用：{err}");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 默认存储目录落在 LOCALAPPDATA 下的 photo-viewer 里。
    #[test]
    fn default_store_dir_is_under_local_appdata() {
        let dir = default_store_dir();
        assert!(dir.ends_with("embeddings"), "默认目录名不对：{}", dir.display());
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            assert!(
                dir.starts_with(PathBuf::from(local)),
                "默认目录应位于 LOCALAPPDATA 下：{}",
                dir.display()
            );
        }
    }

    /// fp16 存回后相似度基本不变。
    #[test]
    fn fp16_storage_keeps_similarity() {
        let dir = temp_dir("photo-viewer-store-fp16");
        let mut store = EmbeddingStore::open(dir.clone(), 10).unwrap();
        let path = dir.join("a.png");
        let rec = record(&path, 0.5);
        let original = rec.vector.clone();
        store.insert(rec).unwrap();
        let loaded = store.find_by_path(&path).unwrap();
        let dot: f32 = original
            .iter()
            .zip(loaded.vector.iter())
            .map(|(a, b)| a * b)
            .sum();
        assert!((dot - 1.0).abs() < 1e-2, "fp16 往返后相似度应接近 1：{dot}");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
