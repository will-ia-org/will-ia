//! Regressão do tremor da conversa que segue o fim: mede, quadro a quadro, onde o fim do
//! conteúdo é DESENHADO em relação à borda da janela. O egui aplica a rolagem no fim do
//! passe (e corrige com o tamanho antigo), então sem um passe extra o fim fica fora do
//! lugar por 1–2 quadros a cada crescimento. Ver `ThreadsPage::chat_ui` (`request_discard`).
#[cfg(test)]
mod t {
    #[derive(Clone, Copy)]
    enum Scenario {
        Static,
        /// +1 linha a cada 10 quadros (texto em streaming)
        Grow,
        /// a última linha alterna 1↔2 linhas a cada 30 quadros (cursor "|" que quebra a linha)
        Flip,
    }

    /// devolve, por quadro, (offset, folga desenhada = fim do conteúdo − borda inferior da janela)
    fn run(
        sc: Scenario,
        stick: bool,
        animated: bool,
        call: bool,
        discard: bool,
        frames: usize,
    ) -> Vec<(f32, f32)> {
        let ctx = egui::Context::default();
        if discard {
            ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(4).unwrap());
        }
        let mut out = Vec::new();
        for f in 0..frames {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                time: Some(f as f64 * 0.016),
                ..Default::default()
            };
            let mut end_y = 0.0f32;
            let mut res = (0.0f32, 0.0f32);
            let mut full = ctx.run_ui(raw, |ui| {
                let r = egui::ScrollArea::vertical()
                    .id_salt("chat")
                    .auto_shrink([false, false])
                    .max_height(400.0)
                    .stick_to_bottom(stick)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add_space(6.0);
                        let extra = match sc {
                            Scenario::Grow => f / 10,
                            _ => 0,
                        };
                        for i in 0..(40 + extra) {
                            ui.label(format!("mensagem {i}"));
                            ui.add_space(4.0);
                        }
                        if matches!(sc, Scenario::Flip) && (f / 30) % 2 == 1 {
                            ui.label("linha extra do cursor");
                        }
                        ui.add_space(8.0);
                        end_y = ui.cursor().top();
                        if call {
                            let a = if animated {
                                egui::style::ScrollAnimation::default()
                            } else {
                                egui::style::ScrollAnimation::none()
                            };
                            ui.scroll_to_cursor_animation(Some(egui::Align::BOTTOM), a);
                        }
                    });
                res = (r.state.clamped_offset().y, end_y - r.inner_rect.bottom());
                if discard && call && (end_y - r.inner_rect.bottom()).abs() > 0.5 {
                    ui.ctx().request_discard("seguir o fim");
                }
            });
            full.textures_delta.clear();
            out.push(res);
        }
        out
    }

    fn jump(sc: Scenario, stick: bool, animated: bool, discard: bool) -> (f32, usize) {
        let v = run(sc, stick, animated, true, discard, 90);
        let gaps: Vec<f32> = v[30..].iter().map(|(_, g)| *g).collect();
        let (mn, mx) = gaps
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), g| (a.min(*g), b.max(*g)));
        let changes = gaps
            .windows(2)
            .filter(|w| (w[0] - w[1]).abs() > 0.5)
            .count();
        (mx - mn, changes)
    }

    #[test]
    fn follow_end_with_extra_pass_does_not_jump() {
        for sc in [Scenario::Static, Scenario::Grow, Scenario::Flip] {
            let (var, changes) = jump(sc, false, false, true);
            assert!(
                var < 0.5 && changes == 0,
                "passe extra ainda treme: {var}px, {changes}"
            );
        }
    }

    #[test]
    fn without_extra_pass_the_end_jumps_while_content_grows() {
        // documenta o defeito: sem o 2º/3º passe o fim sai do lugar quando cresce
        let (var, _) = jump(Scenario::Grow, false, false, false);
        assert!(var > 10.0, "esperava salto, veio {var}px");
        // e a rolagem animada (versão 0.1.44/45) mexe mais que a instantânea
        let (_, instant) = jump(Scenario::Grow, false, false, false);
        let (_, animated) = jump(Scenario::Grow, true, true, false);
        assert!(
            animated > instant,
            "animada {animated} × instantânea {instant}"
        );
    }
}
