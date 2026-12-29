//! The code of a class is generated in a module inside the one that has the struct or the `impl`,
//! where a relative path in a type needs one more `super`.

use proc_macro2::Ident;
use syn::{
  fold::{fold_expr_path, fold_path, fold_type_path, Fold},
  ExprPath, ItemMod, Path, PathSegment, QSelf, Type, TypePath,
};

use crate::{NapiClass, NapiFn, NapiFnArg, NapiFnArgKind};

struct ToHelperMod;

impl Fold for ToHelperMod {
  fn fold_path(&mut self, path: Path) -> Path {
    let mut path = fold_path(self, path);
    // `self` alone is the receiver of a method, for example in the length of an array.
    if path.leading_colon.is_none() && path.segments.len() > 1 {
      let first = &mut path.segments[0].ident;
      let parent = Ident::new("super", first.span());
      if first == "self" {
        *first = parent;
      } else if first == "super" {
        path.segments.insert(0, PathSegment::from(parent));
      }
    }
    path
  }

  /// Its paths are relative to itself.
  fn fold_item_mod(&mut self, item: ItemMod) -> ItemMod {
    item
  }

  fn fold_type_path(&mut self, ty: TypePath) -> TypePath {
    let segments = ty.path.segments.len();
    let mut ty = fold_type_path(self, ty);
    move_trait_end(&mut ty.qself, ty.path.segments.len() - segments);
    ty
  }

  fn fold_expr_path(&mut self, expr: ExprPath) -> ExprPath {
    let segments = expr.path.segments.len();
    let mut expr = fold_expr_path(self, expr);
    move_trait_end(&mut expr.qself, expr.path.segments.len() - segments);
    expr
  }
}

/// `position` counts the segments that name the trait in `<Type as path::Trait>::Output`.
fn move_trait_end(qself: &mut Option<QSelf>, added_segments: usize) {
  if let Some(qself) = qself.as_mut().filter(|qself| qself.position > 0) {
    qself.position += added_segments;
  }
}

fn to_helper_mod(ty: &Type) -> Type {
  ToHelperMod.fold_type(ty.clone())
}

impl NapiClass {
  pub(super) fn to_helper_mod(&self) -> Self {
    let mut class = self.clone();
    for field in &mut class.fields {
      field.ty = to_helper_mod(&field.ty);
    }
    class
  }
}

impl NapiFn {
  pub(super) fn to_helper_mod(&self) -> Self {
    let mut napi_fn = self.clone();
    napi_fn.ret = napi_fn.ret.as_ref().map(to_helper_mod);
    for NapiFnArg { kind, .. } in &mut napi_fn.args {
      match kind {
        NapiFnArgKind::PatType(arg) => *arg.ty = to_helper_mod(&arg.ty),
        NapiFnArgKind::Callback(callback) => {
          for ty in callback.args.iter_mut().chain(&mut callback.ret) {
            *ty = to_helper_mod(ty);
          }
        }
      }
    }
    napi_fn
  }
}
