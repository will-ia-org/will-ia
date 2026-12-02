# epaint 0.37.0 (cópia corrigida)

Cópia do `epaint` 0.37.0 do crates.io (sem `benches/`), usada pelo workspace via
`[patch.crates-io]` no `Cargo.toml` da raiz.

## Única mudança

`src/text/text_layout.rs`, função `line_break`: `first_row_indentation` passa a ser
zerada depois da primeira quebra de linha normal (procure por `will-ia:`).

## Por quê

No chat (Threads), o Markdown da resposta vira vários rótulos na mesma linha. Quando
um rótulo começava no meio da linha (depois de quebra simples, negrito, código, link)
e, após a primeira quebra, vinha uma palavra sem espaço mais larga que a linha inteira
(URL, caminho, token, hash), o `epaint` aplicava a indentação da primeira linha de
novo: a linha saía mais larga que o limite e deslocada para a esquerda, por cima da
lista de threads.

## Quando remover

Ao atualizar o egui/epaint: confira se a versão nova já corrige isso (texto curto e,
na mesma linha, `| PalavraSemEspaco…` com umas 400 letras); se sim, apague esta pasta,
o `[patch.crates-io]` e o `exclude`.
