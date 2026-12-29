use std::cell::Cell;

/// How a nested `PathBuf` or `OsString` is spelled, independent of whether the
/// container around it is itself a return type.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PathJsForm {
  /// Follow `is_return_ty`.
  Inherit,
  /// Value is passed to JavaScript (`ToNapiValue`).
  JsString,
  /// Value is read from JavaScript (`FromNapiValue`).
  PathLike,
}

thread_local! {
  pub(super) static PATH_JS_FORM: Cell<PathJsForm> = const { Cell::new(PathJsForm::Inherit) };
}

pub(super) struct PathJsFormGuard(PathJsForm);

impl PathJsFormGuard {
  pub(super) fn set(form: PathJsForm) -> Self {
    Self(PATH_JS_FORM.with(|form_slot| form_slot.replace(form)))
  }
}

impl Drop for PathJsFormGuard {
  fn drop(&mut self) {
    PATH_JS_FORM.with(|form_slot| form_slot.set(self.0));
  }
}

pub(super) fn path_renders_as_js_string(is_return_ty: bool) -> bool {
  match PATH_JS_FORM.with(|form_slot| form_slot.get()) {
    PathJsForm::Inherit => is_return_ty,
    PathJsForm::JsString => true,
    PathJsForm::PathLike => false,
  }
}

pub(super) fn is_os_string_or_path_buf(ty: &syn::Type) -> bool {
  match ty {
    syn::Type::Reference(reference) => is_os_string_or_path_buf(&reference.elem),
    syn::Type::Group(group) => is_os_string_or_path_buf(&group.elem),
    syn::Type::Paren(paren) => is_os_string_or_path_buf(&paren.elem),
    syn::Type::Path(syn::TypePath {
      qself: None, path, ..
    }) => path.segments.last().is_some_and(|segment| {
      let name = segment.ident.to_string();
      matches!(segment.arguments, syn::PathArguments::None)
        && (name == "OsString" || name == "PathBuf")
    }),
    _ => false,
  }
}
