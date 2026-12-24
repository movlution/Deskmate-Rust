//! Bounded WinRT preparation and readback on converter workers. Cancellation
//! does not terminate a foreign process or publish incomplete output.
use std::sync::atomic::{AtomicBool,Ordering};
use std::time::{Duration,Instant};
use windows::Foundation::{AsyncStatus,IAsyncOperation,IAsyncAction};
use windows::core::{Error,Result,RuntimeType};
use windows::Win32::Foundation::{E_ABORT,ERROR_TIMEOUT};
const LIMIT:Duration=Duration::from_secs(45);
const POLL:Duration=Duration::from_millis(20);
fn reason(stop:&AtomicBool,since:Instant)->Option<Error>{
    if stop.load(Ordering::Acquire){Some(Error::from_hresult(E_ABORT))}
    else if since.elapsed()>=LIMIT{Some(Error::from_hresult(ERROR_TIMEOUT.to_hresult()))}
    else{None}
}
pub fn op<T:RuntimeType+'static>(job:IAsyncOperation<T>,stop:&AtomicBool)->Result<T>{
    let since=Instant::now();
    while job.Status()?==AsyncStatus::Started{
        if let Some(e)=reason(stop,since){let _=job.Cancel();return Err(e)}
        std::thread::sleep(POLL);
    }
    if let Some(e)=reason(stop,since){return Err(e)}
    job.GetResults()
}
pub fn action(job:IAsyncAction,stop:&AtomicBool)->Result<()>{
    let since=Instant::now();
    while job.Status()?==AsyncStatus::Started{
        if let Some(e)=reason(stop,since){let _=job.Cancel();return Err(e)}
        std::thread::sleep(POLL);
    }
    if let Some(e)=reason(stop,since){return Err(e)}
    job.GetResults()
}
