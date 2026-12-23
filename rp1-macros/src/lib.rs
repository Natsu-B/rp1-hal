use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, ItemFn, ItemStatic, ext::IdentExt, parse_macro_input};

fn error(message: &str) -> TokenStream {
    syn::Error::new(proc_macro2::Span::call_site(), message)
        .to_compile_error()
        .into()
}

#[proc_macro_derive(Message, attributes(message))]
pub fn message(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    if !input.generics.params.is_empty() {
        return error("Message requires a concrete fixed-width struct");
    }
    let repr_c = input
        .attrs
        .iter()
        .any(|a| a.path().is_ident("repr") && a.parse_args::<syn::Ident>().is_ok_and(|r| r == "C"));
    if !repr_c {
        return error("Message requires #[repr(C)] (packed and native enums are unsupported)");
    }
    let Data::Struct(data) = input.data else {
        return error("use integer fields for wire enums and validate after reception");
    };
    let name = input.ident;
    let types: Vec<_> = data.fields.iter().map(|f| &f.ty).collect();
    let fields: Vec<syn::Member> = match &data.fields {
        Fields::Named(f) => f
            .named
            .iter()
            .map(|f| syn::Member::Named(f.ident.clone().unwrap()))
            .collect(),
        Fields::Unnamed(f) => (0..f.unnamed.len())
            .map(|i| syn::Member::Unnamed(syn::Index::from(i)))
            .collect(),
        Fields::Unit => return error("Message must not be empty"),
    };
    let mut wire_name = None;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("message")) {
        let result = attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("name") || wire_name.is_some() {
                return Err(meta.error("expected a single message name"));
            }
            let value: syn::LitStr = meta.value()?.parse()?;
            if value.value().is_empty() {
                return Err(meta.error("message name must not be empty"));
            }
            wire_name = Some(value);
            Ok(())
        });
        if let Err(e) = result {
            return e.into_compile_error().into();
        }
        if wire_name.is_none() {
            return error("expected a message name");
        }
    }
    let seed = match &wire_name {
        Some(literal) => quote!(#literal),
        None => quote!(::core::concat!(
            ::core::module_path!(),
            "::",
            ::core::stringify!(#name)
        )),
    };
    let export = wire_name.map(|literal| {
        let labels = fields.iter().map(|field| match field {
            syn::Member::Named(id) => id.unraw().to_string(),
            syn::Member::Unnamed(index) => format!("field_{}", index.index),
        });
        quote! {
            impl ::rp1_proto::messages::Export for #name {
                const LAYOUT: ::rp1_proto::messages::Layout = ::rp1_proto::messages::Layout::Struct {
                    name: #literal,
                    fields: &[#(::rp1_proto::messages::Field {
                        name: #labels,
                        offset: ::core::mem::offset_of!(Self, #fields),
                        ty: &::rp1_proto::messages::Descriptor::of::<#types>(),
                    }),*],
                };
            }
        }
    });
    quote! {
        #export
        const _: () = {
            ::core::assert!(::core::mem::size_of::<#name>() > 0, "Message must not be empty");
            ::core::assert!(::core::mem::size_of::<#name>() == 0 #( + ::core::mem::size_of::<#types>() )*, "Message must have no padding");
        };
        unsafe impl ::rp1_proto::Message for #name {
            const TYPE_ID: u64 = {
                let mut h = ::rp1_proto::hash(#seed.as_bytes());
                h ^= ::core::mem::size_of::<Self>() as u64;
                #( h = h.wrapping_mul(0x100_0000_01b3) ^ <#types as ::rp1_proto::Message>::TYPE_ID;
                   h = h.wrapping_mul(0x100_0000_01b3) ^ ::core::mem::offset_of!(Self, #fields) as u64; )*
                h
            };
        }
    }.into()
}

#[proc_macro_attribute]
pub fn entry(args: TokenStream, input: TokenStream) -> TokenStream {
    let core = args.to_string();
    if core != "proc0" && core != "proc1" {
        return error("entry requires proc0 or proc1");
    }
    let f = parse_macro_input!(input as ItemFn);
    if f.sig.inputs.len() != 2
        || f.sig.asyncness.is_some()
        || f.sig.unsafety.is_some()
        || !f.sig.generics.params.is_empty()
        || !matches!(&f.sig.output, syn::ReturnType::Type(_, t) if matches!(t.as_ref(), syn::Type::Never(_)))
    {
        return error("entry must be fn(core: Proc0/Proc1, resources: rp1::Proc0/1Resources) -> !");
    }
    let name = &f.sig.ident;
    let wrapper = format_ident!("__rp1_{}_main", core);
    let token = format_ident!("{}", if core == "proc0" { "Proc0" } else { "Proc1" });
    let resources = format_ident!("{}Resources", token);
    // The generated resources of a declaration in which proc1 serves SCMI require this entry.
    let entry =
        (core == "proc1").then(|| quote!(impl rp1::__Proc1Entry for rp1::Proc1Resources {}));
    // The constructor takes this core's token, so a `rp1` path that names the other core's
    // resources does not compile.
    quote! {
        #f
        #entry
        #[unsafe(no_mangle)]
        unsafe extern "C" fn #wrapper() -> ! {
            let __rp1_core = unsafe { ::rp1_rt::#token::new() };
            let __rp1_resources = unsafe { rp1::#resources::new(&__rp1_core) };
            #name(__rp1_core, __rp1_resources)
        }
    }
    .into()
}

/// Bind a named RP1 IRQ to one core. Use `proc0` or `proc1`, optionally followed by
/// `sram`; handlers otherwise start in ISRAM. System IRQ names are reserved. `SysTick` binds
/// the core's SysTick exception when the core declares `systick = true`.
#[proc_macro_attribute]
pub fn interrupt(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args with syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated);
    let mut args = args.iter();
    let core = match args.next().map(ToString::to_string).as_deref() {
        Some("proc0") => 0,
        Some("proc1") => 1,
        _ => return error("interrupt requires proc0 or proc1, optionally followed by sram"),
    };
    let mut sram = false;
    for arg in args {
        match arg.to_string().as_str() {
            "sram" if !sram => sram = true,
            _ => return error("invalid or repeated interrupt option"),
        }
    }
    let mut f = parse_macro_input!(input as ItemFn);
    let unit = match &f.sig.output {
        syn::ReturnType::Default => true,
        syn::ReturnType::Type(_, ty) => {
            matches!(ty.as_ref(), syn::Type::Tuple(t) if t.elems.is_empty())
        }
    };
    if !f.sig.inputs.is_empty()
        || !unit
        || f.sig.asyncness.is_some()
        || f.sig.unsafety.is_some()
        || f.sig.constness.is_some()
        || f.sig.abi.is_some()
        || !f.sig.generics.params.is_empty()
        || f.sig.generics.where_clause.is_some()
    {
        return error(
            "interrupt handler must be a safe, non-async fn NAME() with no generics or return value",
        );
    }
    let name = &f.sig.ident;
    let unraw = name.unraw();
    if matches!(
        unraw.to_string().as_str(),
        "PCIE_OUT" | "PROC_MISC" | "CLOCKS_DEFAULT"
    ) {
        return error("this interrupt is reserved for rp1-platform");
    }
    let bank0 = unraw == "IO_BANK0";
    // SysTick is the core's exception 15, not an RP1 IRQ: the declaration's `systick = true`
    // admits it, and its vector names the same symbol.
    let systick = unraw == "SysTick";
    let symbol = if bank0 {
        format!("__rp1_p{core}_IO_BANK0_user")
    } else {
        format!("__rp1_p{core}_{unraw}")
    };
    let wrapper = format_ident!("{symbol}_trampoline");
    let ownership = format_ident!("__irq_proc{core}");
    let declared = if bank0 {
        format_ident!("Bank0Declared")
    } else {
        format_ident!("Declared")
    };
    // SRAM handlers must also be boundaries for the automatic ISRAM planner.
    let section = if sram {
        format!(".text.rp1_cold.{symbol}")
    } else {
        format!(".isram.text.{symbol}")
    };
    let attrs = core::mem::take(&mut f.attrs);
    let cfg: Vec<_> = attrs
        .iter()
        .filter(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
        .collect();
    let line = (!systick).then(|| {
        quote! {
            #(#cfg)*
            const _: ::rp1_rt::pac::Interrupt = ::rp1_rt::pac::Interrupt::#name;
        }
    });
    quote! {
        #line
        #(#cfg)*
        const _: () = {
            fn check<T: crate::rp1::#ownership::#declared>() {}
            let _ = check::<crate::rp1::#ownership::#name>;
        };
        #(#cfg)*
        impl crate::rp1::#ownership::Handler for crate::rp1::#ownership::#name {}
        #(#attrs)*
        #[allow(non_snake_case)]
        #[unsafe(export_name = #symbol)]
        #[cfg_attr(all(target_arch = "arm", target_os = "none"), unsafe(link_section = #section))]
        unsafe extern "C" fn #wrapper() {
            #[allow(non_snake_case)]
            #[inline(always)]
            #f
            #name()
        }
    }
    .into()
}

#[proc_macro_attribute]
pub fn isram(args: TokenStream, input: TokenStream) -> TokenStream {
    if !args.is_empty() {
        return error("isram takes no arguments");
    }
    let f = parse_macro_input!(input as ItemFn);
    // Only the bare-metal RP1 target has ISRAM; host builds (tests, Linux users of rp1-proto)
    // keep ordinary placement and inlining.
    quote!(
        #[cfg_attr(
            all(target_arch = "arm", target_os = "none"),
            unsafe(link_section = ".isram.text"),
            inline(never)
        )]
        #f
    )
    .into()
}

/// Rarely executed code that must stay in shared SRAM: automatic ISRAM placement
/// (`cargo rp1 build`) stops at these functions even when an ISRAM function calls them.
#[proc_macro_attribute]
pub fn cold(args: TokenStream, input: TokenStream) -> TokenStream {
    if !args.is_empty() {
        return error("cold takes no arguments");
    }
    let f = parse_macro_input!(input as ItemFn);
    quote!(
        #[cold]
        #[inline(never)]
        #[cfg_attr(
            all(target_arch = "arm", target_os = "none"),
            unsafe(link_section = ".text.rp1_cold")
        )]
        #f
    )
    .into()
}

/// Placement mark for the resident part (design C-1): code and state that a later application
/// reload must leave in place. Reload is not implemented; the mark only chooses the input
/// section, inside the output section the item already goes to, and only on the RP1 target:
///
/// - a function goes to `.text.rp1_cold.rp1_resident.<name>`: shared SRAM, never moved by the
///   automatic ISRAM plan. rp1-rt's `link.x` keeps these sections together at the start of
///   `.text.cold`, between `__rp1_resident_text` and `__rp1_resident_text_end`, so that
///   `cargo rp1 check` can count their calls to code that is not resident;
/// - `#[resident(isram)]` puts a function in `.isram.rp1_resident.<name>` instead, never inlined
///   (as `#[isram]`): ISRAM, loaded by both cores from one image, at the start of `.isram`
///   between `__rp1_resident_isram` and `__rp1_resident_isram_end`;
/// - a `static` goes to `.bss.rp1_resident.<name>`, so its value must be zero or uninitialised
///   (LLVM refuses other values in a `.bss` section; tested below);
/// - `#[resident(shared)]` puts a `static` in `.shared.rp1_resident.<name>`: shared SRAM, loaded
///   with the image, under the rules of `#[shared]` (a `SharedSafe` type, no `static mut`).
///
/// The item must not set its own `link_section`.
#[proc_macro_attribute]
pub fn resident(args: TokenStream, input: TokenStream) -> TokenStream {
    let place = match args.to_string().as_str() {
        "" => Resident::Default,
        "isram" => Resident::Isram,
        "shared" => Resident::Shared,
        _ => return error("resident takes no argument, `isram` or `shared`"),
    };
    let item = parse_macro_input!(input as syn::Item);
    let (attrs, ident) = match &item {
        syn::Item::Fn(f) => (&f.attrs, &f.sig.ident),
        syn::Item::Static(s) => (&s.attrs, &s.ident),
        _ => return error("resident applies to a function or a static"),
    };
    if attrs
        .iter()
        .any(|a| quote!(#a).to_string().contains("link_section"))
    {
        return error("resident sets the section itself; remove link_section");
    }
    let section = match resident_section(&item, place, &ident.to_string()) {
        Ok(section) => section,
        Err(message) => return error(message),
    };
    let inline = matches!(place, Resident::Isram).then(|| quote!(#[inline(never)]));
    let check = match (&item, place) {
        (syn::Item::Static(s), Resident::Shared) => {
            if matches!(s.mutability, syn::StaticMutability::Mut(_)) {
                return error("shared static mut is forbidden; use a SharedSafe type");
            }
            let ty = &s.ty;
            Some(
                quote!(const _: () = { fn check<T: ::rp1_proto::SharedSafe>() {} let _ = check::<#ty>; };),
            )
        }
        _ => None,
    };
    quote!(
        #check
        #[cfg_attr(
            all(target_arch = "arm", target_os = "none"),
            unsafe(link_section = #section)
        )]
        #inline
        #item
    )
    .into()
}

#[derive(Clone, Copy)]
enum Resident {
    Default,
    Isram,
    Shared,
}

/// The input section `#[resident]` gives `item` named `name`.
fn resident_section(item: &syn::Item, place: Resident, name: &str) -> Result<String, &'static str> {
    let prefix = match (item, place) {
        (syn::Item::Fn(_), Resident::Default) => ".text.rp1_cold.rp1_resident",
        (syn::Item::Fn(_), Resident::Isram) => ".isram.rp1_resident",
        (syn::Item::Static(_), Resident::Default) => ".bss.rp1_resident",
        (syn::Item::Static(_), Resident::Shared) => ".shared.rp1_resident",
        (syn::Item::Fn(_), Resident::Shared) => return Err("resident(shared) applies to a static"),
        _ => return Err("resident(isram) applies to a function"),
    };
    Ok(format!("{prefix}.{name}"))
}

#[proc_macro_attribute]
pub fn shared(args: TokenStream, input: TokenStream) -> TokenStream {
    if !args.is_empty() {
        return error("shared takes no arguments");
    }
    let s = parse_macro_input!(input as ItemStatic);
    if matches!(s.mutability, syn::StaticMutability::Mut(_)) {
        return error("shared static mut is forbidden; use a SharedSafe type");
    }
    let ty = &s.ty;
    quote! {
        const _: () = { fn check<T: ::rp1_proto::SharedSafe>() {} let _ = check::<#ty>; };
        #[unsafe(link_section = ".shared")]
        #s
    }
    .into()
}

fn local(input: TokenStream, core: &str) -> TokenStream {
    let s = parse_macro_input!(input as ItemStatic);
    if matches!(s.mutability, syn::StaticMutability::Mut(_)) {
        return error("core-local static mut is forbidden; use Cell or RefCell");
    }
    let ItemStatic {
        attrs,
        vis,
        ident,
        ty,
        expr,
        ..
    } = s;
    let core = format_ident!("{}", core);
    quote! {
        #(#attrs)* #vis static #ident: ::rp1_rt::Local<#ty, ::rp1_rt::#core> =
            ::rp1_rt::Local::new(#expr);
    }
    .into()
}
#[proc_macro_attribute]
pub fn proc0(args: TokenStream, input: TokenStream) -> TokenStream {
    if !args.is_empty() {
        return error("proc0 takes no arguments");
    }
    local(input, "Proc0")
}
#[proc_macro_attribute]
pub fn proc1(args: TokenStream, input: TokenStream) -> TokenStream {
    if !args.is_empty() {
        return error("proc1 takes no arguments");
    }
    local(input, "Proc1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn section(item: &str, place: Resident) -> Result<String, &'static str> {
        resident_section(&syn::parse_str(item).unwrap(), place, "X")
    }

    #[test]
    fn each_kind_of_item_gets_its_section() {
        assert_eq!(
            section("fn f() {}", Resident::Default).unwrap(),
            ".text.rp1_cold.rp1_resident.X"
        );
        assert_eq!(
            section("fn f() {}", Resident::Isram).unwrap(),
            ".isram.rp1_resident.X"
        );
        assert_eq!(
            section("static S: u8 = 0;", Resident::Default).unwrap(),
            ".bss.rp1_resident.X"
        );
        assert_eq!(
            section("static S: u8 = 0;", Resident::Shared).unwrap(),
            ".shared.rp1_resident.X"
        );
        assert!(section("fn f() {}", Resident::Shared).is_err());
        assert!(section("static S: u8 = 0;", Resident::Isram).is_err());
    }

    /// The claim in the documentation of `resident`: on the RP1 target a non-zero static in the
    /// section `#[resident]` gives it does not build, and a zero one does.
    #[test]
    fn a_non_zero_static_in_the_resident_bss_section_is_refused() {
        let bss = section("static S: u32 = 0;", Resident::Default).unwrap();
        let dir = std::env::temp_dir().join(format!("rp1-macros-resident-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        let build = |value: u32| {
            let source = dir.join(format!("resident-bss-{value}.rs"));
            std::fs::write(
                &source,
                format!(
                    "#![no_std]\n#[unsafe(link_section = \"{bss}\")]\n#[used]\npub static X: u32 = {value};\n"
                ),
            )
            .unwrap();
            Command::new(&rustc)
                .args([
                    "--edition",
                    "2024",
                    "--crate-type",
                    "lib",
                    "--emit=obj",
                    "-O",
                ])
                .args(["--target", "thumbv7m-none-eabi", "-o"])
                .arg(source.with_extension("o"))
                .arg(&source)
                .output()
                .unwrap()
        };
        let zero = build(0);
        assert!(
            zero.status.success(),
            "{}",
            String::from_utf8_lossy(&zero.stderr)
        );
        let one = build(1);
        assert!(!one.status.success());
        assert!(String::from_utf8_lossy(&one.stderr).contains("cannot have non-zero bytes"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
