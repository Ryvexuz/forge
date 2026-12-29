//! Makes pipelines, and keeps what the driver compiled for the next start.
//!
//! Compiling the shaders of a scene takes a driver many seconds. Most drivers keep the results
//! themselves, but in one folder of limited size for all programs, and once that is full they compile
//! everything again at every start. So a program that calls [`keep_pipelines_in`] before it opens a
//! context has a file of its own. Tests need not call it: theirs is below the folder that Cargo built
//! them in.
use crate::GpuContext;
use picture_blocks::Sum;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

/// What the file begins with, before the sum of the rest.
const HEAD: &[u8; 16] = b"forge pipelines1";
/// A larger one is started over. Pipelines of materials that nobody uses any more would otherwise stay.
const MOST: u64 = 256 << 20;
/// How many files of other cards and older versions stay beside it.
const OTHERS: usize = 3;
/// It is written once no pipeline was made for so long, or after so many times that.
const CALM: Duration = Duration::from_secs(2);
const PATIENCE: usize = 10;

static FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);
/// One for each [`place`] of a device that has a file. They go with their contexts.
static KEPT: Mutex<Vec<(usize, Arc<Kept>)>> = Mutex::new(Vec::new());
static MADE: AtomicU64 = AtomicU64::new(0);

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Has contexts that are opened from now on keep compiled pipelines in this folder. It is for files
/// that can be made again, and somebody who may write there has to be trusted like the program.
pub fn keep_pipelines_in(folder: &Path) {
    *lock(&FOLDER) = Some(folder.to_path_buf());
}

/// Where Cargo puts tests and benchmarks there is a folder for their pipelines, too: beside `deps`, or
/// beside `build` where it has `build/<crate>/<sum>/out` instead.
fn beside_tests(program: &Path) -> Option<PathBuf> {
    let folder = program.parent()?;
    let place = match folder.file_name()?.to_str()? {
        "deps" => folder,
        "out" => folder.ancestors().nth(3)?,
        _ => return None,
    };
    let known = place == folder || place.file_name()? == "build";
    known.then(|| place.with_file_name("pipelines"))
}

fn of_tests() -> Option<PathBuf> {
    beside_tests(&std::env::current_exe().ok()?)
}

/// How many pipelines this process has made. For tests, as each takes a while.
#[must_use]
pub fn pipelines_made() -> u64 {
    MADE.load(Ordering::Relaxed)
}

/// Makes a pipeline, with what an earlier start has left of it. `description` needs no `cache`.
pub fn render_pipeline(
    device: &wgpu::Device,
    description: &wgpu::RenderPipelineDescriptor,
) -> wgpu::RenderPipeline {
    let kept = kept_of(device);
    let cache = kept.as_ref().and_then(|kept| lock(&kept.cache).clone());
    let made = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        cache: cache.as_ref(),
        ..description.clone()
    });
    note(kept.as_ref());
    made
}

/// The same for one that computes.
pub fn compute_pipeline(
    device: &wgpu::Device,
    description: &wgpu::ComputePipelineDescriptor,
) -> wgpu::ComputePipeline {
    let kept = kept_of(device);
    let cache = kept.as_ref().and_then(|kept| lock(&kept.cache).clone());
    let made = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        cache: cache.as_ref(),
        ..description.clone()
    });
    note(kept.as_ref());
    made
}

/// Where a device is in memory, which is no other place as long as it is there. Devices themselves
/// compare by numbers that every context counts for itself, so the only ones of two contexts are equal.
/// Only Vulkan keeps pipelines, and others have no place.
#[cfg(not(target_vendor = "apple"))]
fn place(device: &wgpu::Device) -> Option<usize> {
    // SAFETY: nothing is done with it but to look where it is.
    let raw = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }?;
    Some(std::ptr::from_ref(&*raw).addr())
}

#[cfg(target_vendor = "apple")]
const fn place(_: &wgpu::Device) -> Option<usize> {
    None
}

fn kept_of(device: &wgpu::Device) -> Option<Arc<Kept>> {
    let place = place(device)?;
    let all = lock(&KEPT);
    let (_, kept) = all.iter().find(|(of, _)| *of == place)?;
    Some(kept.clone())
}

fn note(kept: Option<&Arc<Kept>>) {
    MADE.fetch_add(1, Ordering::Relaxed);
    let Some(kept) = kept else { return };
    kept.made.fetch_add(1, Ordering::Relaxed);
    if !kept.waits.swap(true, Ordering::AcqRel) {
        let kept = Arc::downgrade(kept);
        // Without a thread it is written when the context goes.
        let _ = threads::spawn_beside("pipelines to disk", move || wait_and_write(&kept));
    }
}

/// Writes the file once no pipeline has been made for a while, or many have.
fn wait_and_write(kept: &Weak<Kept>) {
    let mut last = None;
    for turn in 0.. {
        {
            let Some(kept) = kept.upgrade() else { return };
            let made = kept.made.load(Ordering::Relaxed);
            if last.replace(made) == Some(made) || turn == PATIENCE {
                kept.write();
                return;
            }
        }
        std::thread::sleep(CALM);
    }
}

struct Kept {
    /// Until the context goes.
    cache: Mutex<Option<wgpu::PipelineCache>>,
    file: PathBuf,
    made: AtomicU64,
    /// A thread waits to write the file.
    waits: AtomicBool,
    /// How many bytes are in the file, of which a driver only ever adds some. Locked by whoever writes it.
    written: Mutex<usize>,
}

impl Kept {
    /// Writes down what is new since the last time.
    fn write(&self) {
        profiler::zone!("pipelines to disk");
        let mut written = lock(&self.written);
        // What is made from here on needs another turn.
        self.waits.store(false, Ordering::Release);
        let cache = lock(&self.cache).clone();
        let Some(data) = cache.and_then(|cache| cache.get_data()) else {
            return;
        };
        if data.len() == *written {
            return;
        }
        let done = || -> std::io::Result<()> {
            let folder = self.file.parent().unwrap_or(Path::new("."));
            std::fs::create_dir_all(folder)?;
            // Others may write the same file, here and in other programs. Whoever is last wins, and
            // none is ever half there.
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("{}.{}.{next}", self.file.display(), std::process::id());
            let bytes = [&HEAD[..], &Sum::of_all(&[&data]).bytes(), &data].concat();
            std::fs::write(&name, bytes)?;
            std::fs::rename(&name, &self.file).inspect_err(|_| {
                let _ = std::fs::remove_file(&name);
            })?;
            clean(folder, &self.file)
        };
        // A start without the file takes longer, and that is all.
        if done().is_ok() {
            *written = data.len();
        }
    }
}

/// Removes the oldest files but for a few.
fn clean(folder: &Path, own: &Path) -> std::io::Result<()> {
    let mut others = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if entry.path() != own {
            others.push((entry.metadata()?.modified()?, entry.path()));
        }
    }
    others.sort();
    for (_, old) in others.iter().rev().skip(OTHERS) {
        // Somebody else may have done it.
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

/// What an earlier start has written, if all of it is there.
fn read(file: &Path) -> Option<Vec<u8>> {
    if std::fs::metadata(file).ok()?.len() > MOST {
        return None;
    }
    let mut bytes = std::fs::read(file).ok()?;
    let (head, rest) = bytes.split_at_checked(HEAD.len())?;
    let (sum, data) = rest.split_at_checked(16)?;
    if head != HEAD || sum != Sum::of_all(&[data]).bytes() {
        return None;
    }
    bytes.drain(..HEAD.len() + 16);
    Some(bytes)
}

/// Has a new context keep its pipelines, if there is a folder for them.
pub(crate) fn begin(ctx: &GpuContext) {
    let Some(folder) = lock(&FOLDER).clone().or_else(of_tests) else {
        return;
    };
    if !ctx.features.contains(wgpu::Features::PIPELINE_CACHE) {
        return;
    }
    let Some(place) = place(&ctx.device) else {
        return;
    };
    let shaders = &crate::scene::sum_of_shaders().bytes()[..8];
    let shaders: String = shaders.iter().map(|byte| format!("{byte:02x}")).collect();
    let card = &ctx.adapter_info;
    let file = folder.join(format!("{:04x}_{:04x}_{shaders}", card.vendor, card.device));
    let data = read(&file);
    let written = data.as_ref().map_or(0, Vec::len);
    // SAFETY: the bytes are what `get_data` returned when a program of ours wrote the file, as its
    // beginning and the sum say. wgpu and the driver compare the versions of both and start over
    // where they differ. Somebody who wants to do harm could forge the file, but only with the rights
    // of the user, who could then change the program itself.
    let cache = unsafe {
        ctx.device
            .create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("pipelines"),
                data: data.as_deref(),
                fallback: true,
            })
    };
    let kept = Kept {
        cache: Mutex::new(Some(cache)),
        file,
        made: AtomicU64::new(0),
        waits: AtomicBool::new(false),
        written: Mutex::new(written),
    };
    lock(&KEPT).push((place, Arc::new(kept)));
}

/// The context goes. When this returns, nobody here holds on to its device.
pub(crate) fn end(device: &wgpu::Device) {
    let Some(place) = place(device) else { return };
    let kept = {
        let mut all = lock(&KEPT);
        let at = all.iter().position(|(of, _)| *of == place);
        at.map(|at| all.swap_remove(at).1)
    };
    let Some(kept) = kept else { return };
    if kept.waits.load(Ordering::Acquire) {
        kept.write();
    }
    let _written = lock(&kept.written);
    lock(&kept.cache).take();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_have_a_folder_where_cargo_builds_them() {
        let of = |program: &str| beside_tests(Path::new(program));
        let folder = Some(PathBuf::from("/t/debug/pipelines"));
        assert_eq!(of("/t/debug/deps/scene-12ab"), folder);
        assert_eq!(of("/t/debug/build/gpu/12ab/out/scene-12ab"), folder);
        assert_eq!(of("/t/debug/broadsword_game"), None);
        assert_eq!(of("/games/out/game"), None);
        assert_eq!(of("/home/a/games/out/game"), None);
        assert!(of_tests().is_some(), "this is a test itself");
    }
}
