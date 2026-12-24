use serde_json::{json, Value};
use std::time::Instant;
#[cfg(target_os="linux")]
use std::fs::OpenOptions;

pub fn capabilities() -> Value {
    #[cfg(target_os="macos")]
    let metal = {
        extern "C" { fn kh_metal_available()->i32; }
        // Probe queue creation only. GPU commands require a separate approval.
        if unsafe {kh_metal_available()}==1 {"unverified"} else {"unavailable"}
    };
    #[cfg(not(any(target_os="linux",target_os="macos")))]
    let metal="unavailable";
    #[cfg(not(target_os="linux"))]
    return json!({"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
        "kfd_read_write":false,"kfd_error":"Linux only","hip":"unavailable",
        "metal":metal,"profiles":if metal=="unavailable"{json!(["cpu-smoke"])}else{json!(["cpu-smoke","metal-copy"])},"max_running":1});
    #[cfg(target_os="linux")]
    linux_capabilities()
}

#[cfg(target_os="linux")]
fn linux_capabilities() -> Value {
    let kfd = OpenOptions::new().read(true).write(true).open("/dev/kfd");
    let hip_available = kfd.is_ok() && std::path::Path::new("/opt/rocm/lib/libamdhip64.so").is_file();
    json!({"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
        "kfd_read_write":kfd.is_ok(),"kfd_error":kfd.err().map(|e|e.to_string()),
        "hip":if !hip_available {
            "unavailable"
        } else {"unverified"},
        "profiles":["cpu-smoke","hip-benchmark"],"max_running":1})
}

pub fn execute(profile: &str) -> Result<Value,String> {
    match profile {
        #[cfg(target_os="macos")]
        "metal-copy" => metal(),
        "cpu-smoke" => {
            let start = Instant::now();
            let sum: u64 = (1..=std::hint::black_box(1_000_000u64)).sum();
            if sum != 500000500000 {return Err("checksum mismatch".into())}
            Ok(json!({"sum":sum,"elapsed_us":start.elapsed().as_micros()}))
        }
        #[cfg(target_os="linux")]
        "hip-benchmark" => hip(),
        #[cfg(not(target_os="linux"))]
        "hip-benchmark" => Err("HIP requires Linux with ROCm".into()),
        _ => Err("unsupported profile".into())
    }
}

#[cfg(target_os="linux")]
fn hip() -> Result<Value,String> {
    use std::ffi::{c_int,c_void};
    OpenOptions::new().read(true).write(true).open("/dev/kfd")
        .map_err(|e|format!("/dev/kfd: {e}"))?;
    // Fixed ROCm ABI. This runs only in a short-lived, single-task process.
    unsafe {
        let lib = libc::dlopen(c"/opt/rocm/lib/libamdhip64.so".as_ptr(), libc::RTLD_NOW);
        if lib.is_null() {return Err("cannot load /opt/rocm/lib/libamdhip64.so".into())}
        macro_rules! symbol {
            ($name:literal,$ty:tt) => {{
                let ptr = libc::dlsym(lib,concat!($name,"\0").as_ptr().cast());
                if ptr.is_null() {return Err(format!("missing {}",$name))}
                std::mem::transmute::<*mut c_void,unsafe extern "C" fn $ty -> c_int>(ptr)
            }}
        }
        let allocate = symbol!("hipMalloc",(*mut *mut c_void, usize));
        let fill = symbol!("hipMemset",(*mut c_void,c_int,usize));
        let sync = symbol!("hipDeviceSynchronize",());
        let copy = symbol!("hipMemcpyDtoH",(*mut c_void,*mut c_void,usize));
        let free = symbol!("hipFree",(*mut c_void,));
        let check = |op:&str, code:c_int| if code==0 {Ok(())} else {Err(format!("{op}: HIP error {code}"))};
        const SIZE: usize = 16*1024*1024;
        const N: usize = 32;
        let mut gpu = std::ptr::null_mut();
        check("allocate",allocate(&mut gpu,SIZE))?;
        let result = (|| -> Result<Value,String> {
            check("warmup",fill(gpu,0,SIZE))?;
            check("sync",sync())?;
            let start = Instant::now();
            for i in 1..=N {check("fill",fill(gpu,i as i32,SIZE))?}
            check("sync",sync())?;
            let elapsed = start.elapsed().as_secs_f64();
            let mut data = vec![0u8;SIZE];
            check("readback",copy(data.as_mut_ptr().cast(),gpu,SIZE))?;
            if data.iter().any(|&b|b!=N as u8) {return Err("readback mismatch".into())}
            Ok(json!({"bytes_per_fill":SIZE,"iterations":N,"seconds":elapsed,
                "fill_GB_s":(SIZE*N) as f64/elapsed/1e9,"verified":true}))
        })();
        check("free",free(gpu))?;
        result
    }
}

#[cfg(target_os="macos")]
fn metal() -> Result<Value,String> {
    extern "C" {
        fn kh_metal_copy(bytes:usize, iterations:u32, elapsed:*mut u64)->i32;
    }
    const SIZE:usize=16*1024*1024;
    const N:u32=32;
    let mut ns=0;
    // The synchronous Objective-C function writes one u64 before success.
    match unsafe { kh_metal_copy(SIZE,N,&mut ns) } {
        0=>Ok(json!({"verified":true,"bytes_per_copy":SIZE,"iterations":N,"elapsed_ns":ns,
            "copy_GB_s":SIZE as f64*N as f64/ns as f64})),
        1=>Err("Metal device or command queue unavailable".into()),
        5=>Err("Metal readback mismatch".into()),
        _=>Err("Metal allocation or command failed".into()),
    }
}
