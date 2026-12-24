use super::*;

pub(super) fn discard_panic_payload(payload: Box<dyn Any + Send + 'static>) {
  // The original unwind is already caught, so ordinary payloads should be
  // destroyed normally. A hostile payload destructor can panic again; catch
  // that nested unwind and leak only its new payload, whose destructor is
  // likewise untrusted.
  if let Err(nested_payload) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
    std::mem::forget(nested_payload);
  }
}

#[derive(Default)]
pub(super) struct RetainedPanicPayload(Option<Box<dyn Any + Send + 'static>>);

impl RetainedPanicPayload {
  pub(super) fn capture(&mut self, payload: Box<dyn Any + Send + 'static>) {
    if self.0.is_some() {
      discard_panic_payload(payload);
    } else {
      self.0 = Some(payload);
    }
  }

  pub(super) fn is_some(&self) -> bool {
    self.0.is_some()
  }

  pub(super) fn resume(mut self) -> ! {
    resume_unwind(
      self
        .0
        .take()
        .expect("a retained panic payload must remain owned"),
    )
  }
}

impl Drop for RetainedPanicPayload {
  fn drop(&mut self) {
    if let Some(payload) = self.0.take() {
      discard_panic_payload(payload);
    }
  }
}

pub(super) fn catch_unwind_contained<T>(function: impl FnOnce() -> T) -> Option<T> {
  match catch_unwind(AssertUnwindSafe(function)) {
    Ok(value) => Some(value),
    Err(payload) => {
      discard_panic_payload(payload);
      None
    }
  }
}

pub(super) struct ContainedArc<T: ?Sized> {
  value: Option<Arc<T>>,
}

impl<T: ?Sized> ContainedArc<T> {
  fn new(value: Arc<T>) -> Self {
    Self { value: Some(value) }
  }

  pub(super) fn get(&self) -> &T {
    self
      .value
      .as_deref()
      .expect("the contained Arc must remain owned")
  }

  #[cfg(test)]
  pub(super) fn into_inner(mut self) -> Arc<T> {
    self
      .value
      .take()
      .expect("the contained Arc must remain owned")
  }
}

impl<T: ?Sized> Drop for ContainedArc<T> {
  fn drop(&mut self) {
    if let Some(value) = self.value.take() {
      let _ = catch_unwind_contained(|| drop(value));
    }
  }
}

pub(super) struct ContainedArcSnapshot<I: Copy, T: ?Sized> {
  values: Vec<(I, Arc<T>)>,
}

impl<I: Copy, T: ?Sized> ContainedArcSnapshot<I, T> {
  pub(super) fn new(values: Vec<(I, Arc<T>)>) -> Self {
    Self { values }
  }

  pub(super) fn as_slice(&self) -> &[(I, Arc<T>)] {
    &self.values
  }

  pub(super) fn len(&self) -> usize {
    self.values.len()
  }

  pub(super) fn is_empty(&self) -> bool {
    self.values.is_empty()
  }

  pub(super) fn pop(&mut self) -> Option<(I, ContainedArc<T>)> {
    self
      .values
      .pop()
      .map(|(id, value)| (id, ContainedArc::new(value)))
  }
}

impl<I: Copy, T: ?Sized> Drop for ContainedArcSnapshot<I, T> {
  fn drop(&mut self) {
    while let Some((_, value)) = self.values.pop() {
      let _ = catch_unwind_contained(|| drop(value));
    }
  }
}

struct PanicContainedWaker {
  waker: ManuallyDrop<Waker>,
  generation: Option<u64>,
}

impl std::task::Wake for PanicContainedWaker {
  fn wake(self: Arc<Self>) {
    let _generation = RuntimeGenerationGuard::enter_optional(self.generation);
    let _ = catch_unwind_contained(|| self.waker.wake_by_ref());
  }

  fn wake_by_ref(self: &Arc<Self>) {
    let _generation = RuntimeGenerationGuard::enter_optional(self.generation);
    let _ = catch_unwind_contained(|| self.waker.wake_by_ref());
  }
}

impl Drop for PanicContainedWaker {
  fn drop(&mut self) {
    let _generation = RuntimeGenerationGuard::enter_optional(self.generation);
    let _ = catch_unwind_contained(|| {
      // SAFETY: this is the sole destruction path for the underlying waker.
      unsafe { ManuallyDrop::drop(&mut self.waker) };
    });
  }
}

pub(super) fn panic_contained_waker(waker: Waker) -> Waker {
  Waker::from(Arc::new(PanicContainedWaker {
    waker: ManuallyDrop::new(waker),
    generation: active_runtime_generation(),
  }))
}

struct PanicContainedWakerSource {
  waker: ManuallyDrop<Waker>,
  generation: Option<u64>,
}

impl PanicContainedWakerSource {
  fn new(waker: Waker) -> Self {
    Self {
      waker: ManuallyDrop::new(waker),
      generation: active_runtime_generation(),
    }
  }

  fn as_waker(&self) -> &Waker {
    &self.waker
  }
}

impl Drop for PanicContainedWakerSource {
  fn drop(&mut self) {
    let _generation = RuntimeGenerationGuard::enter_optional(self.generation);
    let _ = catch_unwind_contained(|| {
      // SAFETY: this is the sole destruction path for the source waker.
      unsafe { ManuallyDrop::drop(&mut self.waker) };
    });
  }
}

pub(super) struct PanicContainedWakerCache {
  source: PanicContainedWakerSource,
  contained: Waker,
}

impl PanicContainedWakerCache {
  pub(super) fn new(waker: &Waker) -> Self {
    let generation = active_runtime_generation();
    let _generation = RuntimeGenerationGuard::enter_optional(generation);
    let source = PanicContainedWakerSource::new(waker.clone());
    let contained = panic_contained_waker(source.as_waker().clone());
    Self { source, contained }
  }

  pub(super) fn update(&mut self, waker: &Waker) {
    let will_wake = {
      let _generation = RuntimeGenerationGuard::enter_optional(self.source.generation);
      self.source.as_waker().will_wake(waker)
    };
    if !will_wake {
      *self = Self::new(waker);
    }
  }

  pub(super) fn contained(&self) -> &Waker {
    &self.contained
  }
}

pub(super) fn wake_waker_contained(waker: Waker) {
  // `Waker::wake` consumes the waker, so a panicking wake followed by a
  // panicking RawWaker destructor would double-panic before the outer catch
  // could regain control. Borrow for the wake and contain destruction
  // separately.
  let _ = catch_unwind_contained(|| waker.wake_by_ref());
  let _ = catch_unwind_contained(|| drop(waker));
}

pub(super) fn catch_unwind_join_error<T>(function: impl FnOnce() -> T) -> Result<T, JoinError> {
  match catch_unwind(AssertUnwindSafe(function)) {
    Ok(value) => Ok(value),
    Err(payload) => {
      let error = JoinError::from_panic(&*payload);
      discard_panic_payload(payload);
      Err(error)
    }
  }
}

pub(super) fn panic_payload_to_join_error(payload: Box<dyn Any + Send + 'static>) -> JoinError {
  let error = JoinError::from_panic(&*payload);
  discard_panic_payload(payload);
  error
}

pub(super) struct ContainedTaskOutput<T> {
  output: ManuallyDrop<T>,
  generation: u64,
}

impl<T> ContainedTaskOutput<T> {
  pub(super) fn new(output: T, generation: u64) -> Self {
    Self {
      output: ManuallyDrop::new(output),
      generation,
    }
  }

  pub(super) fn into_inner(mut self) -> T {
    // SAFETY: ownership moves to the JoinHandle caller and `self` is then
    // forgotten so its Drop implementation cannot run a second time.
    let output = unsafe { ManuallyDrop::take(&mut self.output) };
    std::mem::forget(self);
    output
  }
}

impl<T> Drop for ContainedTaskOutput<T> {
  fn drop(&mut self) {
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    let _ = catch_unwind_contained(|| {
      // SAFETY: this is the sole destruction path while the output remains
      // retained by a JoinHandle.
      unsafe { ManuallyDrop::drop(&mut self.output) };
    });
  }
}

pub(super) struct ContainedFuture<F> {
  future: ManuallyDrop<F>,
  generation: u64,
}

impl<F> ContainedFuture<F> {
  pub(super) fn new(future: F, generation: u64) -> Self {
    Self {
      future: ManuallyDrop::new(future),
      generation,
    }
  }
}

impl<F: Future> Future for ContainedFuture<F> {
  type Output = F::Output;

  fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
    // SAFETY: `future` is never moved after `ContainedFuture` is pinned.
    let this = unsafe { self.get_unchecked_mut() };
    let _generation = RuntimeGenerationGuard::enter(this.generation);
    // SAFETY: `ManuallyDrop<F>` has the same layout as `F`, and the field is
    // structurally pinned for the lifetime of `self`.
    unsafe { Pin::new_unchecked(&mut *this.future) }.poll(cx)
  }
}

impl<F> Drop for ContainedFuture<F> {
  fn drop(&mut self) {
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    let _ = catch_unwind_contained(|| {
      // SAFETY: this is the sole destruction path for `future`.
      unsafe { ManuallyDrop::drop(&mut self.future) };
    });
  }
}
