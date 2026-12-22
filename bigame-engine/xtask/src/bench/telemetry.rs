//! GPU clocks, power, temperature and load while something runs: a frame rate
//! alone cannot explain itself.
//!
//! No sample starts a process. Eight forks four times a second raised the
//! workload's run-to-run spread from about 1.4 % to about 9 %, more than most
//! differences a benchmark looks for. The sensors stay open for the whole run
//! and are read in place; NVIDIA's driver, which publishes nothing in sysfs,
//! is read through one `nvidia-smi` in its own loop mode.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bigame_core::hardware::Gpu;
use bigame_core::system_telemetry::CpuTimes;

use super::{interrupt, machine, setting};

const HEADER: &str =
    "elapsed_s,sclk_hz,mclk_hz,power_uw,temp_mc,busy_pct,vram_used_bytes,cpu_pct,cpu_khz";

/// The columns read from the GPU, `sclk_hz` to `vram_used_bytes`.
type GpuFields = [String; 6];

/// A sampler running until it is dropped.
pub struct Telemetry {
    nvidia_smi: Option<Child>,
    stop: Option<Sender<()>>,
    sampler: Option<JoinHandle<()>>,
}

impl Telemetry {
    /// Samples `gpu` into the CSV file `out`, every `INTERVAL` seconds (0.5).
    pub fn start(gpu: &Gpu, out: &Path) -> Result<Self> {
        let interval = Duration::try_from_secs_f64(setting("INTERVAL", 0.5)?)?;
        let mut rows = Rows::create(out).with_context(|| format!("create {}", out.display()))?;
        let (stop, stopped) = channel();
        let mut telemetry = Self {
            nvidia_smi: None,
            stop: Some(stop),
            sampler: None,
        };
        let sample: Box<dyn FnOnce() -> io::Result<()> + Send> = if gpu.driver == "nvidia" {
            let mut child = nvidia_smi(gpu, interval).context("start nvidia-smi")?;
            let output = child.stdout.take().context("nvidia-smi's output")?;
            telemetry.nvidia_smi = Some(child);
            Box::new(move || sample_nvidia(output, &mut rows))
        } else {
            let sensors = Sensors::open(gpu);
            Box::new(move || sample_sysfs(&sensors, interval, &stopped, &mut rows))
        };
        telemetry.sampler = Some(std::thread::spawn(move || {
            if let Err(error) = sample() {
                super::log(format_args!("GPU telemetry stopped: {error}"));
            }
        }));
        Ok(telemetry)
    }
}

impl Drop for Telemetry {
    fn drop(&mut self) {
        self.stop = None;
        if let Some(child) = &mut self.nvidia_smi {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(sampler) = self.sampler.take() {
            let _ = sampler.join();
        }
    }
}

/// `bench gpu-telemetry`: samples until a signal ends it.
pub fn record(card: &str, out: &Path) -> Result<()> {
    let _telemetry = Telemetry::start(&machine::gpu(card)?, out)?;
    interrupt::wait(None, None).map(drop)
}

/// The CSV file, one write per row, and the readings every row ends with.
struct Rows {
    file: File,
    start: Instant,
    cpu: Option<CpuTimes>,
    cpu_clock: Sensor,
}

impl Rows {
    fn create(path: &Path) -> io::Result<Self> {
        let mut file = File::create(path)?;
        writeln!(file, "{HEADER}")?;
        Ok(Self {
            file,
            start: Instant::now(),
            // The counters run since boot: the first row needs a reading to
            // differ from.
            cpu: CpuTimes::read(),
            cpu_clock: Sensor::open(Path::new(
                "/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
            )),
        })
    }

    fn write(&mut self, elapsed: Duration, gpu: &GpuFields) -> io::Result<()> {
        let now = CpuTimes::read();
        let load = self
            .cpu
            .zip(now)
            .and_then(|(then, now)| cpu_load(then, now));
        self.cpu = now;
        let row = format!(
            "{}.{:06},{},{},{}\n",
            elapsed.as_secs(),
            elapsed.subsec_micros(),
            gpu.join(","),
            load.map_or_else(String::new, |load| load.to_string()),
            self.cpu_clock.read()
        );
        self.file.write_all(row.as_bytes())
    }
}

/// Whole percent of all cores, `None` when no time was counted between the
/// two readings.
fn cpu_load(then: CpuTimes, now: CpuTimes) -> Option<u64> {
    (now.busy.saturating_sub(then.busy) * 100).checked_div(now.total.saturating_sub(then.total))
}

/// One sysfs value. What cannot be read is an empty field, never a zero that
/// would be taken for a measurement.
struct Sensor(Option<File>);

impl Sensor {
    fn open(path: &Path) -> Self {
        Self(File::open(path).ok())
    }

    /// Reading at offset 0 makes the kernel produce the value again.
    fn read(&self) -> String {
        let mut value = [0; 64];
        let length = self
            .0
            .as_ref()
            .and_then(|file| file.read_at(&mut value, 0).ok())
            .unwrap_or(0);
        String::from_utf8_lossy(&value[..length]).trim().to_owned()
    }
}

/// amdgpu's sensors, in the order of [`GpuFields`].
struct Sensors([Sensor; 6]);

impl Sensors {
    fn open(gpu: &Gpu) -> Self {
        let hwmon = gpu.hwmon.as_deref().unwrap_or(Path::new("/nonexistent"));
        Self([
            Sensor::open(&hwmon.join("freq1_input")),
            Sensor::open(&hwmon.join("freq2_input")),
            Sensor::open(&hwmon.join("power1_average")),
            Sensor::open(&hwmon.join("temp1_input")),
            Sensor::open(&gpu.device_path.join("gpu_busy_percent")),
            Sensor::open(&gpu.device_path.join("mem_info_vram_used")),
        ])
    }
}

fn sample_sysfs(
    sensors: &Sensors,
    interval: Duration,
    stopped: &Receiver<()>,
    rows: &mut Rows,
) -> io::Result<()> {
    loop {
        let elapsed = rows.start.elapsed();
        rows.write(elapsed, &sensors.0.each_ref().map(Sensor::read))?;
        if stopped.recv_timeout(interval) != Err(RecvTimeoutError::Timeout) {
            return Ok(());
        }
    }
}

fn nvidia_smi(gpu: &Gpu, interval: Duration) -> io::Result<Child> {
    Command::new("nvidia-smi")
        .args(["-i", &gpu.pci_slot, "-lms"])
        .arg(interval.as_millis().to_string())
        .args([
            "--format=csv,noheader,nounits",
            "--query-gpu=clocks.gr,clocks.mem,power.draw,temperature.gpu,utilization.gpu,memory.used",
        ])
        .stdout(Stdio::piped())
        .spawn()
}

/// One row per line `nvidia-smi` prints, until it ends.
fn sample_nvidia(output: ChildStdout, rows: &mut Rows) -> io::Result<()> {
    for line in BufReader::new(output).lines() {
        let line = line?;
        let elapsed = rows.start.elapsed();
        rows.write(elapsed, &nvidia_fields(&line))?;
    }
    Ok(())
}

/// A line of `nvidia-smi` in the units of [`HEADER`], whole MHz, W, °C and
/// MiB first. A reading the board does not have (`[N/A]`: the GTX 1050 Ti
/// Mobile has no power sensor) is an empty field.
fn nvidia_fields(line: &str) -> GpuFields {
    let mut readings = line.split(',').map(str::trim);
    [1_000_000, 1_000_000, 1_000_000, 1000, 1, 1 << 20].map(|unit: u64| {
        readings
            .next()
            .and_then(|reading| reading.split('.').next()?.parse::<u64>().ok())
            .map_or_else(String::new, |value| (value * unit).to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_readings_take_the_units_of_the_csv() {
        assert_eq!(
            nvidia_fields("1721, 3504, 74.89, 83, 100, 3012"),
            [
                "1721000000",
                "3504000000",
                "74000000",
                "83000",
                "100",
                "3158310912"
            ]
        );
        assert_eq!(
            nvidia_fields("1721, 3504, [N/A], 83, [Not Supported], 0"),
            ["1721000000", "3504000000", "", "83000", "", "0"]
        );
    }

    #[test]
    fn a_row_has_every_column_and_leaves_a_missing_sensor_empty() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gpu.csv");
        let mut rows = Rows::create(&path).unwrap();
        rows.cpu_clock = Sensor(None);
        rows.write(
            Duration::from_micros(3_000_042),
            &["1", "2", "", "4", "5", "6"].map(str::to_owned),
        )
        .unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let (header, row) = text.trim_end().split_once('\n').unwrap();
        assert_eq!(header, HEADER);
        assert!(row.starts_with("3.000042,1,2,,4,5,6,"), "{row}");
        assert!(row.ends_with(','), "{row}");
        assert_eq!(row.split(',').count(), HEADER.split(',').count());
    }

    #[test]
    fn processor_load_is_the_difference_between_two_readings() {
        let at = |busy, total| CpuTimes { busy, total };
        assert_eq!(cpu_load(at(1000, 5000), at(1029, 5100)), Some(29));
        assert_eq!(cpu_load(at(1000, 5000), at(1000, 5000)), None);
    }
}
