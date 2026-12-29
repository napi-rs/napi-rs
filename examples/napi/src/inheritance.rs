use std::sync::atomic::{AtomicU32, Ordering};

use napi::bindgen_prelude::*;

/// How many `InheritanceRoot`s were dropped, embedded ones included.
static BASE_DROPS: AtomicU32 = AtomicU32::new(0);
/// How many `InheritanceChild`s were dropped, embedded ones included.
static CHILD_DROPS: AtomicU32 = AtomicU32::new(0);

/// The root of the hierarchy, renamed in JS so parents must resolve by Rust name.
#[napi(js_name = "InheritanceBase")]
pub struct InheritanceRoot {
  pub value: i32,
}

#[napi]
impl InheritanceRoot {
  /// Not inherited: a child is created by its own factory.
  #[napi(constructor)]
  pub fn new(value: i32) -> Self {
    Self { value }
  }

  /// A static member, so not inherited either.
  #[napi(factory)]
  pub fn from_value(value: i32) -> Self {
    Self { value }
  }

  /// Inherited through a shared borrow of the embedded base.
  #[napi]
  pub fn doubled(&self) -> i32 {
    self.value * 2
  }

  /// Inherited through an exclusive borrow of the embedded base.
  #[napi]
  pub fn increment(&mut self) {
    self.value += 1;
  }

  /// The receiver stays rooted and borrowed until the promise settles.
  #[napi]
  pub async fn doubled_later(&self) -> i32 {
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    self.value * 2
  }

  /// Accessors are inherited like methods.
  #[napi(getter)]
  pub fn get_amount(&self) -> i32 {
    self.value
  }

  /// Writes to the embedded base when called on a child.
  #[napi(setter)]
  pub fn set_amount(&mut self, value: i32) {
    self.value = value;
  }

  /// A `Reference` to its own class needs the exact class, so a child cannot
  /// call this.
  #[napi]
  pub fn exact_value(&self, _reference: Reference<InheritanceRoot>) -> i32 {
    self.value
  }

  /// A `Reference` to another class is an ordinary argument, not the
  /// receiver, so a child can call this.
  #[napi]
  pub fn add_other(&self, other: Reference<InheritanceCopyBase>) -> i32 {
    self.value + other.x
  }

  /// Adds `other.extra` to this value. `other` cannot be the receiver itself,
  /// which `&mut self` already borrows, so `child.absorb(child)` throws.
  #[napi]
  pub fn absorb(&mut self, other: Reference<InheritanceChild>) -> i32 {
    self.value += other.extra;
    self.value
  }

  /// Reads `other`, which cannot be the receiver either: a `Reference` could
  /// still write through it while `&self` is live.
  #[napi]
  pub fn peek(&self, other: Reference<InheritanceChild>) -> i32 {
    self.value + other.extra
  }

  /// A setter takes the accessor path, and its `other` cannot be the
  /// receiver either, so `child.absorbed = child` throws.
  #[napi(setter)]
  pub fn set_absorbed(&mut self, other: Reference<InheritanceChild>) {
    self.value += other.extra;
  }

  /// A typed `This` converts with the exact-class check, so this stays exact.
  #[napi]
  pub fn this_value(&self, this: This<&InheritanceRoot>) -> i32 {
    self.value + this.value
  }

  /// An untyped `This` is the receiver object itself, which is fine to inherit.
  #[napi]
  pub fn same_object<'scope>(&'scope self, this: This<'scope>) -> This<'scope> {
    this
  }

  /// A symbol-keyed method, inherited like a named one.
  #[napi(well_known_symbol = "toPrimitive")]
  pub fn primitive(&self, _hint: String) -> i32 {
    self.value
  }

  /// Runs `callback` while the receiver is exclusively borrowed.
  #[napi]
  pub fn reenter(&mut self, callback: Function<(), ()>) -> Result<()> {
    callback.call(())?;
    Ok(())
  }
}

impl Drop for InheritanceRoot {
  /// Counts the drop, so tests can see that an embedded base is dropped once.
  fn drop(&mut self) {
    BASE_DROPS.fetch_add(1, Ordering::SeqCst);
  }
}

/// A child with a field and a method of its own.
#[napi(extends = InheritanceRoot)]
#[repr(C)]
pub struct InheritanceChild {
  // Public deliberately: embedding must not accidentally expose an accessor.
  pub parent: InheritanceRoot,
  pub extra: i32,
}

#[napi]
impl InheritanceChild {
  /// Creates a child around a new base holding `value`.
  #[napi(factory)]
  pub fn create(value: i32, extra: i32) -> Self {
    Self {
      parent: InheritanceRoot { value },
      extra,
    }
  }

  /// Defined on the child only.
  #[napi]
  pub fn own_value(&self) -> i32 {
    self.extra
  }
}

impl Drop for InheritanceChild {
  /// Counts the drop, so tests can compare it with the base's count.
  fn drop(&mut self) {
    CHILD_DROPS.fetch_add(1, Ordering::SeqCst);
  }
}

/// Two levels below the base, with its parent given as a full path.
#[napi(extends = crate::inheritance::InheritanceChild)]
#[repr(C)]
pub struct InheritanceGrandchild {
  parent: InheritanceChild,
  pub leaf: i32,
}

#[napi]
impl InheritanceGrandchild {
  /// Creates a grandchild around a new `InheritanceChild`.
  #[napi(factory)]
  pub fn create(value: i32, extra: i32, leaf: i32) -> Self {
    Self {
      parent: InheritanceChild::create(value, extra),
      leaf,
    }
  }
}

/// Redeclares members of its parent and grandparent with other types.
#[napi(extends = InheritanceChild)]
#[repr(C)]
pub struct InheritanceOverride {
  parent: InheritanceChild,
  /// Hides the root's numeric `value`, which inherited methods still use.
  pub value: String,
}

#[napi]
impl InheritanceOverride {
  /// Creates a child whose own `value` is `label`.
  #[napi(factory)]
  pub fn create(value: i32, extra: i32, label: String) -> Self {
    Self {
      parent: InheritanceChild::create(value, extra),
      value: label,
    }
  }

  /// Overrides the root's method with another signature.
  #[napi]
  pub fn doubled(&self, separator: String) -> String {
    format!("{0}{separator}{0}", self.value)
  }

  /// Overrides the direct parent's method with another return type.
  #[napi]
  pub fn own_value(&self) -> String {
    self.value.clone()
  }
}

/// Shares the base with `InheritanceChild`, but neither accepts the other.
#[napi(extends = InheritanceRoot)]
#[repr(C)]
pub struct InheritanceSibling {
  parent: InheritanceRoot,
}

#[napi]
impl InheritanceSibling {
  /// Creates a sibling around a new base holding `value`.
  #[napi(factory)]
  pub fn create(value: i32) -> Self {
    Self {
      parent: InheritanceRoot { value },
    }
  }
}

/// A `copy` class used as a parent.
#[napi(copy)]
#[derive(Clone, Copy)]
pub struct InheritanceCopyBase {
  pub x: i32,
}

#[napi]
impl InheritanceCopyBase {
  /// Creates a base at `x`.
  #[napi(constructor)]
  pub fn new(x: i32) -> Self {
    Self { x }
  }

  /// Any descendant can be the receiver, but `other` must be an exact base.
  #[napi]
  pub fn add_assign(&mut self, other: InheritanceCopyBase) {
    self.x += other.x;
  }
}

/// A `copy` child, whose parent must be `Copy` too.
#[napi(copy, extends = InheritanceCopyBase)]
#[derive(Clone, Copy)]
#[repr(C)]
pub struct InheritanceCopyChild {
  parent: InheritanceCopyBase,
  pub y: i32,
}

#[napi]
impl InheritanceCopyChild {
  /// Creates a child around a new base at `x`.
  #[napi(factory)]
  pub fn create(x: i32, y: i32) -> Self {
    Self {
      parent: InheritanceCopyBase { x },
      y,
    }
  }
}

/// Takes the child by value, embedded base included.
#[napi]
pub fn inheritance_copy_child_sum(value: InheritanceCopyChild) -> i32 {
  value.parent.x + value.y
}

/// A child in a dotted namespace that its parent is not part of.
#[napi(namespace = "inheritance.nested", extends = InheritanceRoot)]
#[repr(C)]
pub struct InheritanceNamespaced {
  parent: InheritanceRoot,
}

#[napi(namespace = "inheritance.nested")]
impl InheritanceNamespaced {
  /// Creates a namespaced child around a new base holding `value`.
  #[napi(factory)]
  pub fn create(value: i32) -> Self {
    Self {
      parent: InheritanceRoot { value },
    }
  }
}

/// A parent whose `amount` a descendant can read but only it can write.
#[napi]
pub struct InheritanceReadonlyBase {
  amount: i32,
}

#[napi]
impl InheritanceReadonlyBase {
  /// Creates a base holding `amount`.
  #[napi(constructor)]
  pub fn new(amount: i32) -> Self {
    Self { amount }
  }

  /// Inherited by descendants.
  #[napi(getter)]
  pub fn get_amount(&self) -> i32 {
    self.amount
  }

  /// A `Reference` to its own class needs the exact class, so a descendant
  /// cannot write.
  #[napi(setter)]
  pub fn set_amount(&mut self, _reference: Reference<InheritanceReadonlyBase>, amount: i32) {
    self.amount = amount;
  }
}

/// Inherits `amount` as a readonly property.
#[napi(extends = InheritanceReadonlyBase)]
#[repr(C)]
pub struct InheritanceReadonlyChild {
  parent: InheritanceReadonlyBase,
}

#[napi]
impl InheritanceReadonlyChild {
  /// Creates a child around a new base holding `amount`.
  #[napi(factory)]
  pub fn create(amount: i32) -> Self {
    Self {
      parent: InheritanceReadonlyBase { amount },
    }
  }
}

/// The number of dropped `InheritanceRoot`s and `InheritanceChild`s.
#[napi]
pub fn inheritance_drop_counts() -> Vec<u32> {
  vec![
    BASE_DROPS.load(Ordering::SeqCst),
    CHILD_DROPS.load(Ordering::SeqCst),
  ]
}

/// A `&Parent` argument keeps the exact-class check and rejects a child.
#[napi]
pub fn inheritance_exact_argument(value: &InheritanceRoot) -> i32 {
  value.value
}
