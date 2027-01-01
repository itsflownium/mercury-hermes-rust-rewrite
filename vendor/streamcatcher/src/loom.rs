pub(crate) mod cell {
	pub(crate) use UntrackedUnsafeCell as UnsafeCell;

	#[derive(Debug)]
	pub(crate) struct UntrackedUnsafeCell<T>(std::cell::UnsafeCell<T>);

	impl<T> UntrackedUnsafeCell<T> {
		pub(crate) fn new(data: T) -> UntrackedUnsafeCell<T> {
			Self(std::cell::UnsafeCell::new(data))
		}

		pub(crate) fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
			f(self.0.get())
		}

		pub(crate) fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
			f(self.0.get())
		}
	}
}

pub(crate) mod sync {
	pub(crate) use std::sync::{
		atomic::{AtomicUsize, Ordering},
		Arc,
	};

	pub(crate) use futures_util::lock::Mutex;
}

pub(crate) mod thread {
	pub(crate) use std::thread::{spawn, JoinHandle};
}
