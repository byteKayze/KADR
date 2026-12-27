//! Capture the exact native console mode flags around crossterm sessions.
//! Windows crossterm's raw-mode disable may restore cooked defaults rather than
//! the caller's prior flags. Only these two existing handles are affected.
use std::io;

#[cfg(windows)]
mod platform {
    use std::{ffi::c_void, io};
    type Handle = *mut c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn GetConsoleMode(handle: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: Handle, mode: u32) -> i32;
    }
    fn mode(handle:Handle)->io::Result<u32>{
        let mut flags=0;
        // SAFETY: a synchronous Win32 API call, writable local u32, no borrowed storage retained.
        if unsafe{GetConsoleMode(handle,&mut flags)}==0{Err(io::Error::last_os_error())}else{Ok(flags)}
    }
    fn capture(which:u32)->io::Result<(Handle,u32)>{
        // SAFETY: standard handles are borrowed, not closed or replaced here.
        let h=unsafe{GetStdHandle(which)};
        if h.is_null() || h as isize == -1{return Err(io::Error::new(io::ErrorKind::Unsupported,"Console handles unavailable"));}
        mode(h).map(|m|(h,m)).map_err(|_|io::Error::new(io::ErrorKind::Unsupported,"Native console mode unavailable"))
    }
    fn restore_one(h:Handle,m:u32)->io::Result<()>{
        // SAFETY: restore previously captured mode to the same borrowed standard console handle.
        if unsafe{SetConsoleMode(h,m)}==0{return Err(io::Error::last_os_error());}
        if mode(h)?!=m{return Err(io::Error::other("Console mode restoration did not match snapshot"));}
        Ok(())
    }
    pub fn ansi_output_enabled()->bool{capture(-11i32 as u32).is_ok_and(|(_,flags)|flags&4!=0)}
    pub struct Native {input:(Handle,u32),output:(Handle,u32),restored:bool}
    impl Native{
        pub fn capture()->io::Result<Self>{Ok(Self{input:capture(-10i32 as u32)?,output:capture(-11i32 as u32)?,restored:false})}
        pub fn ensure_vt_output(&self)->io::Result<()>{
            // Enabling VT for this session prevents cached ANSI detection from
            // printing literal CSI after a previous exact mode restoration.
            let flags=mode(self.output.0)? | 0x0001 | 0x0004;
            restore_one(self.output.0,flags).map_err(|_|io::Error::new(io::ErrorKind::Unsupported,"Console VT output unavailable"))
        }
        pub fn restore(&mut self)->io::Result<()>{
            // A caller may retry crossterm cleanup after a failed first pass.
            // Every explicit restore must therefore reapply the original flags.
            self.restored=false;
            // Try both modes even if one native API fails.
            let out=restore_one(self.output.0,self.output.1);
            let inp=restore_one(self.input.0,self.input.1);
            let result=out.and(inp);
            if result.is_ok(){self.restored=true;}
            result
        }
    }
    impl Drop for Native{fn drop(&mut self){if !self.restored{let _=self.restore();}}}
}
#[cfg(not(windows))]
mod platform {
    use std::io;
    pub struct Native;
    pub fn ansi_output_enabled()->bool{true}
    impl Native{pub fn capture()->io::Result<Self>{Ok(Self)}pub fn restore(&mut self)->io::Result<()>{Ok(())}pub fn ensure_vt_output(&self)->io::Result<()>{Ok(())}}
}

pub struct ConsoleModes(platform::Native);
impl ConsoleModes{
    pub fn capture()->io::Result<Self>{platform::Native::capture().map(Self)}
    pub fn restore(&mut self)->io::Result<()>{self.0.restore()}
    pub fn ensure_vt_output(&self)->io::Result<()>{self.0.ensure_vt_output()}
}
pub fn ansi_output_enabled()->bool{platform::ansi_output_enabled()}
