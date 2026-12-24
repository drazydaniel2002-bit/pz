//! El estilo: un cartel de carretera de Kentucky visto de noche. Barlow (la letra viene de los
//! rótulos de autopista de California, licencia SIL OFL 1.1), asfalto, blanco hueso y el amarillo de
//! las señales para lo único que hay que pulsar.
use gpui::{div, prelude::*, px, svg, Div, ElementId, FontWeight, Hsla, SharedString, Stateful, Svg};

pub const LETRA: &str = "Barlow";
/// Barlow Condensed, con el nombre que le pone `herramientas/titulos.py`.
pub const TITULOS: &str = "Cuarentena Titulos";

pub const FONDO: u32 = 0x0c100f;
pub const PANEL: u32 = 0x161c1a;
pub const TINTA: u32 = 0xeeeadf;
pub const SUAVE: u32 = 0xbfc3b8;
pub const TENUE: u32 = 0x929a90;
pub const AMARILLO: u32 = 0xf6b52c;
pub const SOBRE_AMARILLO: u32 = 0x1a1403;
pub const ROJO: u32 = 0xe2513f;

pub fn c(hex: u32) -> Hsla {
    gpui::rgb(hex).into()
}

pub fn ca(hex: u32, alfa: f32) -> Hsla {
    let mut h = c(hex);
    h.a = alfa;
    h
}

pub fn texto(tam: f32, peso: FontWeight, color: u32) -> Div {
    div().font_family(LETRA).text_size(px(tam)).font_weight(peso).text_color(c(color))
}

pub fn titular(tam: f32) -> Div {
    div()
        .font_family(TITULOS)
        .text_size(px(tam))
        .line_height(px(tam * 1.02))
        .font_weight(FontWeight::BOLD)
        .text_color(c(TINTA))
}

pub fn icono(nombre: &str, tam: f32, color: u32) -> Svg {
    svg().path(SharedString::from(format!("iconos/{nombre}.svg"))).flex_none().size(px(tam)).text_color(c(color))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tono {
    /// Lo que se ha venido a hacer: uno por pantalla.
    Principal,
    Normal,
    Peligro,
}

pub fn boton(id: impl Into<ElementId>, tono: Tono, alto: f32) -> Stateful<Div> {
    let b = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(9.))
        .h(px(alto))
        .px(px(alto * 0.45))
        .rounded(px(6.))
        .cursor_pointer()
        .font_family(LETRA)
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(if alto >= 50. { 18. } else { 14.5 }))
        .whitespace_nowrap();
    match tono {
        Tono::Principal => b
            .bg(c(AMARILLO))
            .text_color(c(SOBRE_AMARILLO))
            .hover(|s| s.bg(c(0xffc64f)))
            .active(|s| s.bg(c(0xdd9f1c))),
        Tono::Normal => b
            .bg(ca(0x222b28, 0.92))
            .border_1()
            .border_color(ca(TINTA, 0.16))
            .text_color(c(TINTA))
            .hover(|s| s.bg(c(0x2d3834)).border_color(ca(TINTA, 0.32)))
            .active(|s| s.bg(c(0x1b2320))),
        Tono::Peligro => b
            .bg(ca(ROJO, 0.14))
            .border_1()
            .border_color(ca(ROJO, 0.55))
            .text_color(c(0xffb3a8))
            .hover(|s| s.bg(ca(ROJO, 0.28)))
            .active(|s| s.bg(ca(ROJO, 0.1))),
    }
}

/// Un interruptor.
pub fn interruptor(id: impl Into<ElementId>, si: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .w(px(46.))
        .h(px(26.))
        .p(px(3.))
        .rounded_full()
        .cursor_pointer()
        .bg(if si { c(AMARILLO) } else { c(0x39433f) })
        .child(
            div()
                .size(px(20.))
                .rounded_full()
                .ml(px(if si { 20. } else { 0. }))
                .bg(c(if si { SOBRE_AMARILLO } else { SUAVE })),
        )
}

/// Una opción de varias, en fila.
pub fn opcion(id: impl Into<ElementId>, texto: impl Into<SharedString>, elegida: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .h(px(34.))
        .px(px(13.))
        .rounded(px(5.))
        .cursor_pointer()
        .font_family(LETRA)
        .text_size(px(14.5))
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .when(elegida, |d| d.bg(c(AMARILLO)).text_color(c(SOBRE_AMARILLO)))
        .when(!elegida, |d| d.text_color(c(SUAVE)).hover(|s| s.bg(ca(TINTA, 0.08)).text_color(c(TINTA))))
        .child(texto.into())
}

pub fn opciones() -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap(px(2.))
        .p(px(3.))
        .rounded(px(7.))
        .bg(ca(0x000000, 0.35))
        .border_1()
        .border_color(ca(TINTA, 0.1))
}
