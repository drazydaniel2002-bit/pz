//! La ventana: jugar, partidas, gráficos y consola.
use crate::ajustes::{mapas, Ajustes, Inicio, DLSS, IMAGENES_MAX, LIMITES, RESOLUCIONES, TAMANOS};
use crate::estilo::*;
use crate::motor::{self, Aviso};
use crate::novedades::{self, Novedad};
use crate::partidas::{self, Partida};
use crate::{rutas, steam};
use gpui::{
    canvas, div, img, linear_color_stop, linear_gradient, prelude::*, px, Bounds, ClipboardItem, Context, Div,
    ElementInputHandler, EntityInputHandler, FocusHandle, FontWeight, KeyDownEvent, ObjectFit,
    PathPromptOptions, Pixels, Point, ScrollHandle, SharedString, Stateful, UTF16Selection, Window,
    WindowControlArea,
};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

const ALTO_BARRA: f32 = 46.;
const LINEAS_MAX: usize = 2000;

#[derive(Clone, Copy, PartialEq)]
enum Pagina {
    Jugar,
    Partidas,
    Graficos,
    Consola,
}

impl Pagina {
    const TODAS: [(Self, &'static str); 4] =
        [(Self::Jugar, "Jugar"), (Self::Partidas, "Partidas"), (Self::Graficos, "Gráficos"), (Self::Consola, "Consola")];

    /// `CUARENTENA_PAGINA` abre en otra: para las capturas de las pruebas.
    fn primera() -> Self {
        let pedida = std::env::var("CUARENTENA_PAGINA").unwrap_or_default();
        Self::TODAS.iter().find(|(_, n)| *n == pedida).map_or(Self::Jugar, |(p, _)| *p)
    }
}

enum Juego {
    Parado,
    /// Sacando el motor: tarda la primera vez.
    Preparando(Receiver<Result<motor::Partida, String>>),
    Jugando { partida: motor::Partida, desde: Instant },
}

enum Actualizacion {
    Nada,
    Buscando(Receiver<Option<Novedad>>),
    Hay(Novedad),
    Bajando { avance: Receiver<Result<f32, Result<PathBuf, String>>>, parte: f32 },
}

/// Un campo de texto de una línea: escribir, borrar y pegar.
struct Campo {
    texto: String,
    /// Lo que se está componiendo (una tilde a medias, un método de entrada) y aún no es texto.
    a_medias: String,
    foco: FocusHandle,
    max: usize,
}

impl Campo {
    fn nuevo(max: usize, cx: &mut Context<Launcher>) -> Self {
        Self { texto: String::new(), a_medias: String::new(), foco: cx.focus_handle(), max }
    }

    /// Las teclas que no escriben. Las letras llegan por la entrada de texto del sistema: solo así
    /// salen las tildes, que en un teclado español son una tecla aparte.
    fn tecla(&mut self, e: &KeyDownEvent, cx: &mut Context<Launcher>) -> Tecla {
        let k = &e.keystroke;
        let orden = k.modifiers.control || k.modifiers.platform;
        match k.key.as_str() {
            "backspace" if orden => self.texto.clear(),
            "backspace" => {
                self.texto.pop();
            }
            "v" if orden && !k.modifiers.alt => {
                let pegado = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
                self.escribir(&pegado);
            }
            "enter" => return Tecla::Aceptar,
            _ => return Tecla::Otra,
        }
        Tecla::Hecha
    }

    fn escribir(&mut self, s: &str) {
        self.a_medias.clear();
        let sitio = self.max.saturating_sub(self.texto.chars().count());
        self.texto.extend(s.chars().filter(|c| !c.is_control()).take(sitio));
    }
}

enum Tecla {
    Hecha,
    Aceptar,
    Otra,
}

/// La entrada de texto del sistema escribe en el campo que tenga el foco.
impl EntityInputHandler for Launcher {
    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, window: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        // El cursor va siempre al final.
        let n = self.campo_con_foco(window)?.texto.encode_utf16().count();
        Some(UTF16Selection { range: n..n, reversed: false })
    }

    fn marked_text_range(&self, window: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let campo = [&self.nombre, &self.semilla].into_iter().find(|c| c.foco.is_focused(window))?;
        let (n, m) = (campo.texto.encode_utf16().count(), campo.a_medias.encode_utf16().count());
        (m > 0).then_some(n..n + m)
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.campo_con_foco(window) {
            let quedo = std::mem::take(&mut c.a_medias);
            c.escribir(&quedo);
            cx.notify();
        }
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, texto: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.campo_con_foco(window) {
            c.escribir(texto);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, texto: &str, _: Option<Range<usize>>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.campo_con_foco(window) {
            c.a_medias = texto.to_string();
            cx.notify();
        }
    }

    fn bounds_for_range(&mut self, _: Range<usize>, campo: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        Some(campo)
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

pub struct Launcher {
    pagina: Pagina,
    ajustes: Ajustes,
    juego: Option<PathBuf>,
    build: Option<String>,
    mapas: Vec<String>,
    partidas: Vec<Partida>,
    estado: Juego,
    actualizacion: Actualizacion,
    consola: Vec<String>,
    consola_scroll: ScrollHandle,
    /// Lo que pasó y hay que contar.
    error: Option<String>,
    /// La tarjeta gráfica y el ritmo de la última partida, dichos por el motor.
    grafica: Option<String>,
    /// Cómo le fue a DLSS en la última partida.
    dlss: Option<String>,
    ritmo: Option<String>,
    nombre: Campo,
    semilla: Campo,
    mapa: usize,
    /// La partida que se ha pedido borrar y falta confirmar.
    por_borrar: Option<String>,
    raiz: FocusHandle,
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (a, novedad) = channel();
        std::thread::spawn(move || {
            let _ = a.send(novedades::buscar());
        });
        let mut yo = Self {
            pagina: Pagina::primera(),
            ajustes: Ajustes::cargar(),
            juego: None,
            build: None,
            mapas: Vec::new(),
            partidas: Vec::new(),
            estado: Juego::Parado,
            actualizacion: Actualizacion::Buscando(novedad),
            consola: Vec::new(),
            consola_scroll: ScrollHandle::new(),
            error: None,
            grafica: None,
            dlss: None,
            ritmo: None,
            nombre: Campo::nuevo(60, cx),
            semilla: Campo::nuevo(32, cx),
            mapa: 0,
            por_borrar: None,
            raiz: cx.focus_handle(),
        };
        yo.buscar_juego();
        yo.releer();
        window.focus(&yo.raiz, cx);
        // Diez veces por segundo se miran los avisos del motor y de las descargas. Solo se vuelve a
        // dibujar si hay algo nuevo, así que con el juego abierto el launcher no gasta nada.
        cx.spawn_in(window, async move |este, cx| loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            if este.update_in(cx, |yo, window, cx| yo.atender(window, cx)).is_err() {
                break;
            }
        })
        .detach();
        yo
    }

    fn campo_con_foco(&mut self, window: &Window) -> Option<&mut Campo> {
        [&mut self.nombre, &mut self.semilla].into_iter().find(|c| c.foco.is_focused(window))
    }

    fn buscar_juego(&mut self) {
        self.juego = self.ajustes.juego.as_deref().and_then(steam::carpeta_del_juego).or_else(steam::buscar);
        self.build = self.juego.as_deref().and_then(steam::build_de_steam);
        self.mapas = self.juego.as_deref().map(mapas).unwrap_or_default();
        self.mapa = 0;
    }

    fn releer(&mut self) {
        self.partidas = partidas::listar(&rutas::datos());
        self.nombre.texto = partidas::nombre_libre(&rutas::datos(), "Sandbox", "Apocalipsis");
    }

    fn cambiar(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Ajustes)) {
        f(&mut self.ajustes);
        if let Err(e) = self.ajustes.guardar() {
            self.error = Some(format!("No se pudieron guardar los ajustes: {e}"));
        }
        cx.notify();
    }

    fn elegir_carpeta(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pedida = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Elegir la carpeta de Project Zomboid".into()),
        });
        cx.spawn_in(window, async move |este, cx| {
            let Ok(Ok(Some(rutas))) = pedida.await else { return };
            let _ = este.update_in(cx, |yo, _, cx| {
                match rutas.first().and_then(|r| steam::carpeta_del_juego(r)) {
                    Some(juego) => {
                        yo.error = None;
                        yo.cambiar(cx, |a| a.juego = Some(juego));
                        yo.buscar_juego();
                    }
                    None => {
                        yo.error = Some("En esa carpeta no está el juego: elige la que tiene dentro la carpeta «media».".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn jugar(&mut self, inicio: Inicio, cx: &mut Context<Self>) {
        if !matches!(self.estado, Juego::Parado) {
            return;
        }
        let Some(juego) = self.juego.clone() else { return };
        self.error = None;
        self.ritmo = None;
        self.consola.clear();
        let (a, listo) = channel();
        let ajustes = self.ajustes.clone();
        std::thread::spawn(move || {
            let _ = a.send(motor::preparar().and_then(|m| motor::arrancar(&m, &juego, &ajustes, &inicio)));
        });
        self.estado = Juego::Preparando(listo);
        self.pagina = Pagina::Jugar;
        cx.notify();
    }

    fn nueva(&mut self, cx: &mut Context<Self>) {
        let Some(mapa) = self.mapas.get(self.mapa).cloned() else {
            self.error = Some("El juego no tiene mapas con sitio donde aparecer (media/maps).".into());
            return cx.notify();
        };
        let Some(nombre) = partidas::nombre_valido(&self.nombre.texto) else {
            self.error = Some("Ese nombre no vale para una carpeta: prueba con letras y números.".into());
            return cx.notify();
        };
        if self.partidas.iter().any(|p| p.modo == "Sandbox" && p.nombre.eq_ignore_ascii_case(&nombre)) {
            self.error = Some(format!("Ya hay una partida que se llama «{nombre}»."));
            return cx.notify();
        }
        let semilla = self.semilla.texto.trim().trim_start_matches('-').to_string();
        self.jugar(Inicio::Nueva { nombre, mapa, semilla }, cx);
    }

    fn atender(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut algo = false;
        if let Juego::Preparando(listo) = &self.estado {
            match listo.try_recv() {
                Ok(Ok(partida)) => {
                    self.estado = Juego::Jugando { partida, desde: Instant::now() };
                    if self.ajustes.minimizar {
                        window.minimize_window();
                    }
                    algo = true;
                }
                Ok(Err(e)) => {
                    self.error = Some(e);
                    self.estado = Juego::Parado;
                    algo = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.estado = Juego::Parado,
            }
        }
        let mut fin = None;
        if let Juego::Jugando { partida, desde } = &self.estado {
            // El tiempo jugado cambia cada minuto.
            algo |= desde.elapsed().as_secs() % 60 == 0;
            for aviso in partida.avisos.try_iter() {
                algo = true;
                match aviso {
                    Aviso::Linea(l) => {
                        if let Some(g) = l.strip_prefix("graphics: ") {
                            self.grafica = Some(motor::grafica(g));
                        }
                        if let Some(d) = l.strip_prefix("DLSS: ") {
                            self.dlss = Some(motor::dlss(d));
                        }
                        if let Some(r) = l.strip_prefix("frame rate: ") {
                            self.ritmo = Some(motor::ritmo(r));
                        }
                        self.consola.push(l);
                    }
                    Aviso::Fin { bien, codigo } => fin = Some((bien, codigo)),
                }
            }
            if self.consola.len() > LINEAS_MAX {
                self.consola.drain(..self.consola.len() - LINEAS_MAX);
            }
        }
        if let Some((bien, codigo)) = fin {
            self.estado = Juego::Parado;
            if !bien {
                self.error = Some(motor::motivo(&self.consola, codigo));
            }
            self.releer();
            if self.ajustes.minimizar {
                window.activate_window();
            }
        }
        match &mut self.actualizacion {
            Actualizacion::Buscando(r) => match r.try_recv() {
                Ok(Some(n)) => {
                    self.actualizacion = Actualizacion::Hay(n);
                    algo = true;
                }
                Ok(None) | Err(TryRecvError::Disconnected) => self.actualizacion = Actualizacion::Nada,
                Err(TryRecvError::Empty) => {}
            },
            Actualizacion::Bajando { avance, parte } => {
                let mut acabada = None;
                for a in avance.try_iter() {
                    algo = true;
                    match a {
                        Ok(p) => *parte = p,
                        Err(f) => acabada = Some(f),
                    }
                }
                match acabada {
                    Some(Ok(programa)) => {
                        // La nueva se abre y esta se va.
                        match std::process::Command::new(programa).spawn() {
                            Ok(_) => cx.quit(),
                            Err(e) => self.error = Some(format!("Ya está instalada: vuelve a abrir el launcher ({e}).")),
                        }
                        self.actualizacion = Actualizacion::Nada;
                    }
                    Some(Err(e)) => {
                        self.error = Some(e);
                        self.actualizacion = Actualizacion::Nada;
                    }
                    None => {}
                }
            }
            Actualizacion::Nada | Actualizacion::Hay(_) => {}
        }
        if algo {
            if self.pagina == Pagina::Consola {
                self.consola_scroll.scroll_to_bottom();
            }
            cx.notify();
        }
    }

    fn actualizar(&mut self, cx: &mut Context<Self>) {
        let Actualizacion::Hay(n) = &self.actualizacion else { return };
        let n = n.clone();
        let (a, avance) = channel();
        std::thread::spawn(move || {
            let b = a.clone();
            let r = novedades::instalar(&n, move |p| {
                let _ = b.send(Ok(p));
            });
            let _ = a.send(Err(r));
        });
        self.actualizacion = Actualizacion::Bajando { avance, parte: 0. };
        cx.notify();
    }

    fn borrar(&mut self, clave: String, cx: &mut Context<Self>) {
        if self.por_borrar.as_ref() != Some(&clave) {
            self.por_borrar = Some(clave);
            return cx.notify();
        }
        self.por_borrar = None;
        if let Some(p) = self.partidas.iter().find(|p| p.clave() == clave) {
            if let Err(e) = trash::delete(&p.carpeta) {
                self.error = Some(format!("No se pudo mandar la partida a la papelera: {e}"));
            }
        }
        self.releer();
        cx.notify();
    }
}

/// Un botón con su icono.
fn con_icono(b: Stateful<Div>, nombre: &str, tono: Tono, letra: impl Into<SharedString>) -> Stateful<Div> {
    let color = match tono {
        Tono::Principal => SOBRE_AMARILLO,
        Tono::Normal => SUAVE,
        Tono::Peligro => 0xffb3a8,
    };
    b.child(icono(nombre, 17., color)).child(letra.into())
}

fn parrafo(s: impl Into<SharedString>) -> Div {
    texto(15., FontWeight::NORMAL, SUAVE).line_height(px(22.)).child(s.into())
}

/// Una fila de ajuste: qué es y para qué sirve a la izquierda, el mando a la derecha.
fn fila(titulo: &'static str, ayuda: impl Into<SharedString>, mando: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(28.))
        .py(px(15.))
        .border_b_1()
        .border_color(ca(TINTA, 0.08))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(200.))
                .gap(px(3.))
                .child(texto(16., FontWeight::SEMIBOLD, TINTA).child(titulo))
                .child(texto(14., FontWeight::NORMAL, TENUE).line_height(px(19.)).child(ayuda.into())),
        )
        .child(mando)
}

fn reloj(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{} h {:02} min", s / 3600, s / 60 % 60)
    } else {
        format!("{} min", s / 60)
    }
}

// Lo que se ve.
impl Launcher {
    fn barra(&self, cx: &mut Context<Self>) -> Div {
        let arrastre = div().id("arrastre").flex().flex_1().h_full();
        #[cfg(target_os = "windows")]
        let arrastre = arrastre.window_control_area(WindowControlArea::Drag);
        #[cfg(not(target_os = "windows"))]
        let arrastre = arrastre.on_mouse_down(gpui::MouseButton::Left, |_, window, _| window.start_window_move());
        let pestanas = Pagina::TODAS.into_iter().map(|(p, nombre)| {
            let aqui = self.pagina == p;
            div()
                .id(nombre)
                .flex()
                .items_center()
                .h_full()
                .px(px(14.))
                .cursor_pointer()
                .border_b_2()
                .border_color(if aqui { c(AMARILLO) } else { ca(0, 0.) })
                .hover(|s| s.bg(ca(TINTA, 0.06)))
                .child(texto(15., FontWeight::SEMIBOLD, if aqui { TINTA } else { SUAVE }).child(nombre))
                .on_click(cx.listener(move |yo, _, _, cx| {
                    yo.pagina = p;
                    yo.por_borrar = None;
                    if p == Pagina::Partidas {
                        yo.partidas = partidas::listar(&rutas::datos());
                    }
                    if p == Pagina::Consola {
                        yo.consola_scroll.scroll_to_bottom();
                    }
                    cx.notify();
                }))
        });
        let control = |nombre: &'static str, area: WindowControlArea| {
            let cerrar = nombre == "cerrar";
            let d = div()
                .id(nombre)
                .flex()
                .items_center()
                .justify_center()
                .w(px(46.))
                .h_full()
                .hover(move |s| s.bg(if cerrar { c(0xb3382a) } else { ca(TINTA, 0.09) }))
                .child(icono(nombre, 15., SUAVE));
            #[cfg(target_os = "windows")]
            {
                // Windows hace el clic (y las distribuciones de ventana) por su cuenta.
                d.window_control_area(area)
            }
            #[cfg(not(target_os = "windows"))]
            {
                d.on_click(move |_, window, _| match area {
                    WindowControlArea::Min => window.minimize_window(),
                    WindowControlArea::Max => window.zoom_window(),
                    _ => window.remove_window(),
                })
            }
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(px(ALTO_BARRA))
            .bg(ca(FONDO, 0.82))
            .border_b_1()
            .border_color(ca(TINTA, 0.09))
            .child(
                div()
                    .flex_none()
                    .pl(px(22.))
                    .pr(px(20.))
                    .child(titular(21.).child("Cuarentena")),
            )
            .children(pestanas)
            .child(arrastre)
            .child(control("minimizar", WindowControlArea::Min))
            .child(control("maximizar", WindowControlArea::Max))
            .child(control("cerrar", WindowControlArea::Close))
    }

    fn avisos(&self, cx: &mut Context<Self>) -> Option<Div> {
        let e = self.error.clone()?;
        let con_consola = !self.consola.is_empty() && self.pagina != Pagina::Consola;
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(12.))
                .w_full()
                .px(px(22.))
                .py(px(10.))
                .bg(c(0x3a1713))
                .border_b_1()
                .border_color(ca(ROJO, 0.6))
                .child(icono("aviso", 18., 0xff9d8f))
                .child(
                    texto(14.5, FontWeight::MEDIUM, 0xffd9d2).flex_1().min_w_0().line_height(px(19.)).child(e),
                )
                .when(con_consola, |d| {
                    d.child(boton("ver-consola", Tono::Normal, 32.).child("Ver la consola").on_click(cx.listener(
                        |yo, _, _, cx| {
                            yo.pagina = Pagina::Consola;
                            yo.consola_scroll.scroll_to_bottom();
                            cx.notify();
                        },
                    )))
                })
                .child(boton("quitar-aviso", Tono::Normal, 32.).child("Cerrar").on_click(cx.listener(|yo, _, _, cx| {
                    yo.error = None;
                    cx.notify();
                }))),
        )
    }

    fn novedad(&self, cx: &mut Context<Self>) -> Option<Div> {
        let caja = |hijo: Stateful<Div>| div().absolute().top(px(18.)).right(px(22.)).child(hijo);
        match &self.actualizacion {
            Actualizacion::Hay(n) if matches!(self.estado, Juego::Parado) => Some(caja(
                con_icono(
                    boton("actualizar", Tono::Normal, 38.),
                    "bajar",
                    Tono::Normal,
                    if n.falta_motor { "Descargar el motor" } else { "Hay una versión nueva: instalar" },
                )
                    .on_click(cx.listener(|yo, _, _, cx| yo.actualizar(cx))),
            )),
            Actualizacion::Bajando { parte, .. } => Some(caja(
                boton("bajando", Tono::Normal, 38.)
                    .cursor_default()
                    .child(format!("Descargando… {} %", (parte * 100.) as u32)),
            )),
            _ => None,
        }
    }

    fn pagina_jugar(&self, cx: &mut Context<Self>) -> Div {
        let col = div().flex().flex_col().gap(px(16.)).w(px(470.)).max_w_full();
        let botones = || div().flex().flex_wrap().gap(px(10.)).pt(px(8.));
        let col = match (&self.estado, &self.juego) {
            (Juego::Preparando(_), _) => {
                col.child(titular(64.).child("Preparando el motor")).child(parrafo("La primera vez tarda unos segundos."))
            }
            (Juego::Jugando { desde, .. }, _) => col
                .child(titular(64.).child("Estás jugando"))
                .child(parrafo(format!(
                    "{}{}",
                    reloj(desde.elapsed()),
                    self.grafica.as_ref().map(|g| format!(" · {g}")).unwrap_or_default()
                )))
                .child(botones().child(
                    boton("matar", Tono::Peligro, 42.).child("Cerrar el juego sin guardar").on_click(cx.listener(
                        |yo, _, _, _| {
                            if let Juego::Jugando { partida, .. } = &yo.estado {
                                partida.matar();
                            }
                        },
                    )),
                )),
            (Juego::Parado, None) => col
                .child(titular(64.).child("Falta Project Zomboid"))
                .child(parrafo(
                    "El motor usa los mapas, las texturas y los sonidos de tu copia del juego. No aparece en las \
                     bibliotecas de Steam de este equipo: instálalo (build 42) o dime en qué carpeta está.",
                ))
                .child(
                    botones()
                        .child(
                            con_icono(boton("elegir", Tono::Principal, 54.), "carpeta", Tono::Principal, "Elegir la carpeta")
                                .on_click(cx.listener(|yo, _, window, cx| yo.elegir_carpeta(window, cx))),
                        )
                        .child(
                            con_icono(boton("otra-vez", Tono::Normal, 54.), "recargar", Tono::Normal, "Buscar otra vez")
                                .on_click(cx.listener(|yo, _, _, cx| {
                                    yo.buscar_juego();
                                    cx.notify();
                                })),
                        ),
                ),
            (Juego::Parado, Some(_)) => match self.partidas.first() {
                Some(p) => {
                    let clave = p.clave();
                    col.child(texto(16., FontWeight::MEDIUM, SUAVE).child(format!(
                        "{} · {}",
                        p.modo,
                        partidas::hace(p.jugada, SystemTime::now())
                    )))
                    .child(titular(72.).child(p.nombre.clone()))
                    .child(
                        botones()
                            .child(
                                con_icono(boton("continuar", Tono::Principal, 54.), "jugar", Tono::Principal, "Continuar")
                                    .on_click(cx.listener(move |yo, _, _, cx| yo.jugar(Inicio::Cargar(clave.clone()), cx))),
                            )
                            .child(
                                con_icono(boton("menu", Tono::Normal, 54.), "menu", Tono::Normal, "Menú del juego")
                                    .on_click(cx.listener(|yo, _, _, cx| yo.jugar(Inicio::Menu, cx))),
                            ),
                    )
                }
                None => col
                    .child(titular(72.).child("Knox County está en cuarentena"))
                    .child(parrafo("Aún no tienes partidas. Crea tu superviviente en el menú del juego, o entra ya con uno al azar."))
                    .child(
                        botones()
                            .child(
                                con_icono(boton("menu", Tono::Principal, 54.), "jugar", Tono::Principal, "Jugar")
                                    .on_click(cx.listener(|yo, _, _, cx| yo.jugar(Inicio::Menu, cx))),
                            )
                            .child(
                                con_icono(boton("al-azar", Tono::Normal, 54.), "mas", Tono::Normal, "Superviviente al azar")
                                    .on_click(cx.listener(|yo, _, _, cx| {
                                        yo.pagina = Pagina::Partidas;
                                        cx.notify();
                                    })),
                            ),
                    ),
            },
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .justify_end()
            .child(div().px(px(48.)).pb(px(40.)).child(col))
            .child(self.pie(cx))
            .children(self.novedad(cx))
    }

    /// Abajo: cómo va a ir el juego y con qué.
    fn pie(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let a = &self.ajustes;
        let ritmo = match (a.en_pantalla(), a.imagenes) {
            (Some(p), 0 | 1) => format!("Hasta {p} fotogramas por segundo"),
            (Some(p), n) => format!("Hasta {p} en pantalla: {} dibujados × {n}", a.limite),
            (None, 0 | 1) => "Sin límite de fotogramas".into(),
            (None, n) => format!("Sin límite, generación × {n}"),
        };
        let ultima = self.ritmo.as_ref().map(|r| format!("Última partida: {r}"));
        let juego = self.build.as_ref().map(|b| format!("Project Zomboid, build de Steam {b}"));
        div()
            .id("pie")
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(20.))
            .w_full()
            .h(px(46.))
            .px(px(48.))
            .bg(ca(FONDO, 0.78))
            .border_t_1()
            .border_color(ca(TINTA, 0.09))
            .cursor_pointer()
            .hover(|s| s.bg(ca(FONDO, 0.92)))
            .child(texto(14.5, FontWeight::MEDIUM, TINTA).flex_none().child(ritmo))
            .child(
                texto(14., FontWeight::NORMAL, TENUE)
                    .min_w_0()
                    .truncate()
                    .child(ultima.or(juego).unwrap_or_else(|| format!("Cuarentena {}", novedades::version()))),
            )
            .on_click(cx.listener(|yo, _, _, cx| {
                yo.pagina = Pagina::Graficos;
                cx.notify();
            }))
    }

    /// Una página de contenido, con su desplazamiento.
    fn hoja(id: &'static str, titulo: &'static str, contenido: Div) -> Div {
        div().flex().flex_col().flex_1().min_h_0().bg(ca(FONDO, 0.965)).child(
            div()
                .id(id)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(48.))
                .pt(px(30.))
                .pb(px(40.))
                .child(titular(40.).flex_none().pb(px(16.)).child(titulo))
                .child(contenido.flex_none().max_w(px(1000.))),
        )
    }

    fn pagina_graficos(&self, cx: &mut Context<Self>) -> Div {
        let a = &self.ajustes;
        let generacion = opciones().children((0..=IMAGENES_MAX).map(|n| {
            let nombre = match n {
                0 => "Automática".to_string(),
                1 => "Apagada".to_string(),
                n => format!("× {n}"),
            };
            opcion(("generacion", n as usize), nombre, a.imagenes == n)
                .on_click(cx.listener(move |yo, _, _, cx| yo.cambiar(cx, |a| a.imagenes = n)))
        }));
        let resolucion = opciones().children(RESOLUCIONES.iter().map(|&(n, nombre)| {
            opcion(("resolucion", n as usize), nombre, a.resolucion == n)
                .on_click(cx.listener(move |yo, _, _, cx| yo.cambiar(cx, |a| a.resolucion = n)))
        }));
        let nitidez = match a.resolucion {
            100 => "El mundo se dibuja con todos los píxeles de la pantalla. Si tu tarjeta gráfica no llega, baja un punto.".to_string(),
            n => format!("El mundo se dibuja con el {} % de los píxeles y se amplía: menos trabajo para la gráfica, algo menos nítido. Los menús y el texto no cambian.", n * n / 100),
        };
        let con_dlss = opciones().children(DLSS.iter().enumerate().map(|(i, &(clave, nombre, _))| {
            opcion(("dlss", i), nombre, a.dlss == clave)
                .on_click(cx.listener(move |yo, _, _, cx| yo.cambiar(cx, |a| a.dlss = clave.into())))
        }));
        let parte = DLSS.iter().find(|(clave, ..)| *clave == a.dlss).map_or("", |d| d.2);
        let que_hace = match a.dlss.as_str() {
            "off" => "Solo para tarjetas NVIDIA RTX: dibuja el mundo con menos píxeles y los demás los pone la tarjeta. Libera la gráfica, no el procesador.".to_string(),
            "native" => "Dibuja todos los píxeles y DLSS solo alisa los bordes: se ve mejor, pero no va más rápido.".to_string(),
            _ => format!("Dibuja {parte} de los píxeles y DLSS pone los demás. Si tu tarjeta no es una RTX, se usa la resolución del mundo de arriba."),
        };
        let que_hace = match &self.dlss {
            Some(d) if a.dlss != "off" => format!("{que_hace} {d}"),
            _ => que_hace,
        };
        let limite = opciones().children(LIMITES.iter().map(|&n| {
            let nombre = if n == 0 { "Sin límite".to_string() } else { n.to_string() };
            opcion(("limite", n as usize), nombre, a.limite == n)
                .on_click(cx.listener(move |yo, _, _, cx| yo.cambiar(cx, |a| a.limite = n)))
        }));
        let tamano = opciones().children(TAMANOS.iter().enumerate().map(|(i, &t)| {
            opcion(("tamano", i), format!("{} × {}", t.0, t.1), a.tamano == t)
                .on_click(cx.listener(move |yo, _, _, cx| yo.cambiar(cx, |a| a.tamano = t)))
        }));
        let explica = match (a.imagenes, a.en_pantalla()) {
            (0, _) => "Con una tarjeta gráfica aparte, entre cada dos fotogramas dibujados se calcula otro. Con la gráfica del procesador se apaga: ahí quita más de lo que da.".to_string(),
            (1, _) => "Solo se ven los fotogramas que dibuja el motor.".to_string(),
            (n, en_pantalla) => {
                let mas = if n == 2 { "se calcula otro".to_string() } else { format!("se calculan {} más", n - 1) };
                let cuenta = en_pantalla.map_or(String::new(), |p| format!(": {} se ven como {p}", a.limite));
                format!("Entre cada dos fotogramas dibujados {mas}{cuenta}. A cambio, lo que pulsas se ve un fotograma más tarde.")
            }
        };
        let interruptor_de = |id: &'static str, si: bool, f: fn(&mut Ajustes)| {
            interruptor(id, si).on_click(cx.listener(move |yo, _, _, cx| yo.cambiar(cx, f)))
        };
        let contenido = div()
            .flex()
            .flex_col()
            .child(fila("Generación de fotogramas", explica, generacion))
            .child(fila("Resolución del mundo", nitidez, resolucion))
            .child(fila(
                "Resolución dinámica",
                "Si la gráfica no llega a los fotogramas que pides (una horda, una ciudad grande), el mundo se dibuja con menos píxeles hasta que vuelva a llegar.",
                interruptor_de("dinamica", a.dinamica, |a| a.dinamica = !a.dinamica),
            ))
            .child(fila("NVIDIA DLSS", que_hace, con_dlss))
            .child(fila(
                "Ver todo alrededor",
                "Se ve todo lo que rodea a tu personaje, también lo que tiene detrás. Apágalo para jugar con el cono de visión del juego original.",
                interruptor_de("vista", a.vista, |a| a.vista = !a.vista),
            ))
            .child(fila(
                "Fotogramas dibujados por segundo",
                "El máximo que dibuja el motor. Si tu equipo no llega, bájalo: un ritmo parejo se ve mejor que uno alto con tirones.",
                limite,
            ))
            .child(fila(
                "Sincronización vertical",
                "Evita que la imagen se parta en dos, a cambio de algo más de retraso.",
                interruptor_de("vsync", a.vsync, |a| a.vsync = !a.vsync),
            ))
            .child(fila(
                "Pantalla completa",
                "Sin bordes, al tamaño de tu monitor.",
                interruptor_de("completa", a.completa, |a| a.completa = !a.completa),
            ))
            .when(!a.completa, |d| {
                d.child(fila("Tamaño de la ventana", "En píxeles.", tamano)).child(fila(
                    "Fotogramas por segundo a la vista",
                    "En el título de la ventana del juego: los que se ven, los dibujados y los peores.",
                    interruptor_de("ver-fps", a.ver_fps, |a| a.ver_fps = !a.ver_fps),
                ))
            })
            .child(fila(
                "Apartar el launcher al jugar",
                "Se minimiza al empezar y vuelve al salir del juego.",
                interruptor_de("minimizar-al-jugar", a.minimizar, |a| a.minimizar = !a.minimizar),
            ))
            .child(fila(
                "Carpeta del juego",
                self.juego.as_ref().map_or("No encontrada.".to_string(), |j| j.display().to_string()),
                con_icono(boton("carpeta", Tono::Normal, 38.), "carpeta", Tono::Normal, "Cambiar")
                    .on_click(cx.listener(|yo, _, window, cx| yo.elegir_carpeta(window, cx))),
            ))
            .children(self.grafica.as_ref().map(|g| {
                fila("Tarjeta gráfica", format!("La que usó el motor la última vez: {g}"), div())
            }));
        Self::hoja("graficos", "Gráficos", contenido)
    }

    fn campo(&self, id: &'static str, que: fn(&mut Self) -> &mut Campo, campo: &Campo, vacio: &'static str, ancho: f32, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let con_foco = campo.foco.is_focused(window);
        let escrito = format!("{}{}", campo.texto, campo.a_medias);
        let sin_nada = escrito.is_empty();
        let (foco, este) = (campo.foco.clone(), cx.entity());
        div()
            .id(id)
            .track_focus(&campo.foco)
            .relative()
            .flex()
            .items_center()
            .w(px(ancho))
            .h(px(40.))
            .px(px(12.))
            .rounded(px(6.))
            .cursor_text()
            .overflow_hidden()
            .bg(ca(0x000000, 0.4))
            .border_1()
            .border_color(if con_foco { c(AMARILLO) } else { ca(TINTA, 0.18) })
            .child(
                texto(15., FontWeight::MEDIUM, if sin_nada { TENUE } else { TINTA })
                    .whitespace_nowrap()
                    .child(if sin_nada { vacio.to_string() } else { escrito }),
            )
            .when(con_foco, |d| d.child(div().flex_none().w(px(1.5)).h(px(18.)).ml(px(1.)).bg(c(AMARILLO))))
            .on_click(cx.listener(move |yo, _, window, cx| {
                let foco = que(yo).foco.clone();
                window.focus(&foco, cx);
                cx.notify();
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(&foco, ElementInputHandler::new(bounds, este.clone()), cx);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .on_key_down(cx.listener(move |yo, e: &KeyDownEvent, _, cx| {
                match que(yo).tecla(e, cx) {
                    Tecla::Otra => return,
                    Tecla::Aceptar => yo.nueva(cx),
                    Tecla::Hecha => cx.notify(),
                }
                cx.stop_propagation();
            }))
    }

    fn pagina_partidas(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let etiqueta = |s: &'static str, d: Stateful<Div>| {
            div().flex().flex_col().gap(px(6.)).child(texto(14., FontWeight::MEDIUM, SUAVE).child(s)).child(d)
        };
        let puede = matches!(self.estado, Juego::Parado) && self.juego.is_some();
        let nueva = div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(20.))
            .rounded(px(8.))
            .bg(c(PANEL))
            .child(texto(17., FontWeight::SEMIBOLD, TINTA).child("Empezar con un superviviente al azar"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap(px(14.))
                    .child(etiqueta("Nombre", self.campo("nombre", |yo| &mut yo.nombre, &self.nombre, "Nombre de la partida", 260., window, cx)))
                    .child(etiqueta("Semilla (opcional)", self.campo("semilla", |yo| &mut yo.semilla, &self.semilla, "Al azar", 170., window, cx)))
                    .child(
                        con_icono(boton("empezar", Tono::Principal, 40.), "jugar", Tono::Principal, "Empezar")
                            .when(!puede, |d| d.opacity(0.4).cursor_default())
                            .when(puede, |d| d.on_click(cx.listener(|yo, _, _, cx| yo.nueva(cx)))),
                    ),
            )
            .when(self.mapas.len() > 1, |d| {
                d.child(opciones().children(self.mapas.iter().enumerate().map(|(i, m)| {
                    opcion(("mapa", i), m.trim_end_matches(", KY").to_string(), self.mapa == i).on_click(cx.listener(move |yo, _, _, cx| {
                        yo.mapa = i;
                        cx.notify();
                    }))
                })))
            });
        let ahora = SystemTime::now();
        let lista = self.partidas.iter().enumerate().map(|(i, p)| {
            let (cargar, borrar, abrir) = (p.clave(), p.clave(), p.carpeta.clone());
            let segura = self.por_borrar.as_ref() == Some(&borrar);
            div()
                .flex()
                .items_center()
                .gap(px(16.))
                .py(px(12.))
                .border_b_1()
                .border_color(ca(TINTA, 0.08))
                .child(
                    div()
                        .flex_none()
                        .size(px(64.))
                        .rounded(px(5.))
                        .overflow_hidden()
                        .bg(c(0x222b28))
                        .children(p.foto.clone().map(|f| img(f).size_full().object_fit(ObjectFit::Cover))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(texto(18., FontWeight::SEMIBOLD, TINTA).truncate().child(p.nombre.clone()))
                        .child(
                            texto(14., FontWeight::NORMAL, TENUE)
                                .child(format!("{} · {}", p.modo, partidas::hace(p.jugada, ahora))),
                        ),
                )
                .child(
                    con_icono(boton(("cargar", i), Tono::Normal, 38.), "jugar", Tono::Normal, "Cargar")
                        .when(!puede, |d| d.opacity(0.4).cursor_default())
                        .when(puede, |d| {
                            d.on_click(cx.listener(move |yo, _, _, cx| yo.jugar(Inicio::Cargar(cargar.clone()), cx)))
                        }),
                )
                .child(
                    boton(("abrir", i), Tono::Normal, 38.)
                        .child(icono("carpeta", 17., SUAVE))
                        .child("Carpeta")
                        .on_click(move |_, _, cx| cx.reveal_path(&abrir)),
                )
                .child({
                    let tono = if segura { Tono::Peligro } else { Tono::Normal };
                    con_icono(boton(("borrar", i), tono, 38.), "papelera", tono, if segura { "¿Seguro?" } else { "Borrar" })
                        .w(px(124.))
                        .when(puede, |d| d.on_click(cx.listener(move |yo, _, _, cx| yo.borrar(borrar.clone(), cx))))
                        .when(!puede, |d| d.opacity(0.4).cursor_default())
                })
        });
        let vacia = self.partidas.is_empty().then(|| {
            parrafo("Aquí saldrán tus partidas. Las del juego original no se tocan: el motor guarda las suyas aparte, en Zomboid-rs.")
        });
        Self::hoja(
            "partidas",
            "Partidas",
            div().flex().flex_col().gap(px(18.)).child(nueva).child(div().flex().flex_col().children(lista)).children(vacia),
        )
    }

    fn pagina_consola(&self, cx: &mut Context<Self>) -> Div {
        let registros = rutas::launcher().join("registros").join("ultimo.log");
        let lineas = self.consola.iter().rev().take(400).rev().map(|l| {
            let mal = l.contains("panicked") || l.starts_with("ERROR") || l.starts_with("graphics error");
            div()
                .font_family(if cfg!(windows) { "Consolas" } else { "monospace" })
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(c(if mal { 0xff9d8f } else { SUAVE }))
                .child(if l.is_empty() { " ".to_string() } else { l.clone() })
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(14.))
            .px(px(48.))
            .pt(px(30.))
            .pb(px(30.))
            .bg(ca(FONDO, 0.965))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .child(titular(40.).child("Consola"))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                con_icono(boton("copiar", Tono::Normal, 38.), "copiar", Tono::Normal, "Copiar todo").on_click(
                                    cx.listener(|yo, _, _, cx| {
                                        // La ventana solo guarda las últimas líneas; el archivo, todas.
                                        let texto = motor::registro().unwrap_or_else(|| yo.consola.join("\n"));
                                        cx.write_to_clipboard(ClipboardItem::new_string(texto));
                                    }),
                                ),
                            )
                            .child(
                                con_icono(boton("registros", Tono::Normal, 38.), "carpeta", Tono::Normal, "Abrir el registro")
                                    .on_click(move |_, _, cx| cx.reveal_path(&registros)),
                            ),
                    ),
            )
            .child(
                div()
                    .id("lineas")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.consola_scroll)
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(ca(0x000000, 0.5))
                    .children(lineas)
                    .when(self.consola.is_empty(), |d| {
                        d.child(parrafo("Lo que diga el motor mientras juegas sale aquí. Si algo falla, cópialo y mándalo."))
                    }),
            )
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pagina = match self.pagina {
            Pagina::Jugar => self.pagina_jugar(cx),
            Pagina::Partidas => self.pagina_partidas(window, cx),
            Pagina::Graficos => self.pagina_graficos(cx),
            Pagina::Consola => self.pagina_consola(cx),
        };
        div()
            .track_focus(&self.raiz)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(c(FONDO))
            .child(div().absolute().inset_0().child(img("fondo.jpg").size_full().object_fit(ObjectFit::Cover)))
            // El texto va a la izquierda y abajo: ahí el fondo se apaga.
            .child(div().absolute().inset_0().bg(linear_gradient(
                90.,
                linear_color_stop(ca(FONDO, 0.86), 0.),
                linear_color_stop(ca(FONDO, 0.), 0.62),
            )))
            .child(self.barra(cx))
            .children(self.avisos(cx))
            .child(pagina.relative())
    }
}
