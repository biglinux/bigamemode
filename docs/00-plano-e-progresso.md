# Plano e progresso

Situação em 22/12/2026. Base: `abdfac08`, branch `dev-ruscher`. As mudanças
estão na árvore de trabalho, sem commit e sem envio a nenhum servidor.

**Pronto para teste em hardware real.** Nenhuma falha reproduzida ficou sem
correção. O que falta depende de um computador com placa de vídeo, de outros
ambientes gráficos ou de uma decisão sua.

Todo o trabalho técnico foi do agente. As colunas dizem quem pode concluir o que
resta: **R** Rafael, **A** agente com o ambiente liberado.

## P0: dados, configuração presa, acesso indevido, jogo bloqueado

| Item | Critério de aceite | Situação |
|---|---|---|
| Energia e escalonador voltam ao desativar | Estado igual ao de antes em todos os ciclos, com falhas injetadas | Concluído |
| Energia volta depois de desligamento forçado em jogo | Reinício forçado na VM, Turbo desativado, perfil anterior de volta | Concluído |
| Sem registro gravado, o Turbo não liga | Disco sem espaço: recusa com a causa, nada alterado | Concluído |
| Configuração salva em jogo não reinicia o falcond | Mesma execução do serviço até o jogo fechar | Concluído |
| Devolver ao sistema só termina quando tudo voltou | Falha no meio, registro mantido, nova tentativa conclui | Concluído |
| “Tentar novamente” não liga o Turbo | Serviço continua parado | Concluído |
| Helper recusa quem não tem autorização | Todos os métodos privilegiados, em barramento privado | Concluído |

## P1: falcond, detecção, falso sucesso, desempenho

| Item | Critério de aceite | Situação |
|---|---|---|
| Perfis salvos onde o falcond os lê | falcond real informa o perfil do jogo | Concluído |
| Perfis antigos movidos sem perda | Atualização com perfis na pasta errada | Concluído |
| “Aplicado” só com confirmação | Estado de execução anterior é recusado | Concluído |
| Uma fonte de estado para todas as telas | Janela, bandeja, Detalhes e diagnóstico iguais | Concluído |
| Ativação acompanhada pelo systemd | Serviço lento, com falha e mascarado | Concluído |
| Reconexão ao D-Bus | Barramento que surge depois e que reinicia | Concluído |
| Biblioteca aparece na primeira abertura | Sem “Nenhum jogo encontrado” indevido | Concluído |
| Código próprio só em Rust | Nenhum script no repositório; paridade demonstrada | Concluído |
| Lançadores reais (Steam, Heroic, Lutris, Faugus) | Jogo real aberto de cada um, perfil aplicado | **Pendente**, R ou A |
| Efeito em FPS e fluidez | Protocolo de [05-desempenho.md](05-desempenho.md) | **Pendente**, R ou A |
| GPU real, notebook híbrido, V-Cache, FSR 4, lsfg-vk | Um caso por equipamento | **Pendente**, R ou A |

## P2: telas e acabamento

| Item | Critério de aceite | Situação |
|---|---|---|
| Uma ação por estado, com as frases combinadas | Capturas de cada estado | Concluído |
| Nomes, teclado, contraste, texto grande | Árvore de acessibilidade e medição | Concluído |
| 29 idiomas completos | Nenhuma mensagem pendente | Concluído |
| Plasma e Big WindowMaker, com e sem bandeja | Abrir, minimizar, reabrir e sair | **Pendente**, R ou A |
| Fala do Orca | Percurso da tela inicial | **Pendente**, A |
| Uso por pessoas | Alguém que não conhece o falcond ativa, joga e desfaz | **Pendente**, R |
| “Desativar Turbo” e “Voltar ao normal” | Diferença clara para quem abre pela primeira vez | **Aberto**, decisão de R |
| Islandês | Leitura por pessoa nativa | **Pendente**, R |

## Etapas do pedido

| Etapa | Situação | Registro |
|---|---|---|
| 0. Inventário e referência | Concluída | [01](01-auditoria-e-paridade.md), [05](05-desempenho.md) |
| 1. falcond | Concluída na VM | [02](02-falcond.md) |
| 2. Restauração, segurança, Rust | Concluída na VM | [02](02-falcond.md), [03](03-rust-e-arquitetura.md) |
| 3. Otimizações chegam ao jogo | Parcial: falta jogo e GPU reais | [01](01-auditoria-e-paridade.md) |
| 4. Telas | Concluída, menos os ambientes reais | [04](04-ux-e-acessibilidade.md) |
| 5. Medição em jogos | Bloqueada: protocolo e ferramenta prontos | [05](05-desempenho.md) |
| 6. Validação | Concluída, menos hardware físico | [06](06-testes-e-regressoes.md) |

## Próximos passos

1. Instalar o pacote em um computador real e fazer o teste de cinco minutos de
   [07-entrega-e-reversao.md](07-entrega-e-reversao.md).
2. Autorizar uma máquina para o protocolo de medição.
3. Rever o diff e decidir como dividir em commits. São mais de 100 arquivos: a
   revisão fica melhor em partes.
4. Decidir o número da versão. O pacote ainda se chama `3.0.0-1`, igual ao já
   publicado.
