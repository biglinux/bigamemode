# Testes e regressões

Só entram aqui resultados obtidos nesta versão. Nada foi testado em hardware
físico: isso está na lista de lacunas.

## Ambientes

| Nome | O que é | O que valida |
|---|---|---|
| Computador de desenvolvimento | Manjaro, Linux 6.18, Rust 1.99.1 e 1.88 | Compilação, testes automatizados, verificações do pacote |
| Máquina virtual | BigLinux/Manjaro, 4 núcleos, 3 GB, systemd 262, D-Bus, Polkit, falcond 2.0.14, `scx_loader`, power-profiles-daemon 0.30, sessão Wayland oculta, sem GPU | Serviços reais, restauração, pacote, telas |
| Contêiner `archlinux:base-devel` | O mesmo do CI, criado do zero, Rust 1.100.1 | Passos do CI e pacote só com as dependências declaradas |
| QEMU de usuário | Opteron_G1, SandyBridge, Haswell, EPYC-Milan | Conjunto de instruções. É **simulação** de processador |

Na máquina virtual, “jogo” é um programa de teste com o nome e a árvore de
processos de um jogo.

## Suíte do projeto

De `bigame-engine/`:

```bash
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings -A clippy::assert_is_empty
cargo test --locked --workspace
cargo test --locked --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps
cargo build --release --locked --workspace
cargo test --release --locked --workspace
./target/release/bigame-ui --diagnostics
cargo check --frozen --workspace --all-targets --all-features
cargo +1.88.0 check --locked --workspace --all-targets --all-features
cargo xtask strings --check
cargo xtask authorization target/debug/bigame-daemon
```

| Verificação | Resultado |
|---|---|
| Formatação, `check`, Clippy | Aprovados |
| Testes, nas três formas (padrão, `--all-features`, `--release`) | 1.092 aprovados, 0 reprovados, 1 ignorado em cada uma |
| Documentação, compilação `release`, `--diagnostics` | Aprovados |
| Compilação congelada e Rust 1.88 | Aprovadas |
| Catálogo de mensagens e 29 traduções (`msgfmt --check`) | Aprovados |
| Autorização: 13 chamadas privilegiadas | Todas recusadas |

Os passos do CI foram repetidos no contêiner, com o Rust 1.100.1: todos
aprovados. Isso inclui os 1.092 testes em um Opteron de 2003 emulado, sem AVX2
nem BMI2.

O commit original tinha 1.065 testes.

- **Ignorado, 1:** `widgets::turbo_art::tests::render_the_stages`. Gera imagens
  para uma pessoa olhar; não verifica nada sozinho.
- **Exceção do Clippy:** `assert_is_empty` é uma decisão anterior do projeto,
  registrada em [CI.md](CI.md). Nenhuma outra foi criada.
- **Preexistente:** no commit original, `cargo fmt --check` falhava em
  `processes.rs`. Corrigido.

## Falcond real: antes e depois

O mesmo roteiro foi executado com o helper original e com o novo.

| Roteiro | Original | Nova |
|---|---|---|
| Perfil salvo e jogo aberto | Perfil não aplicado | Aplicado |
| Escalonador geral do falcond, Turbo desativado | Continua carregado | Volta o de antes |
| falcond morto durante a partida | Energia presa em `performance` | Energia volta |
| Serviço que leva 12 s para parar | Diz que terminou antes da hora | Acompanha até o fim |
| Unidade mascarada | Erro genérico | Respeitada, com a causa |
| Configuração salva durante a partida | Pode reiniciar o serviço | Espera o jogo fechar |
| Desligamento forçado em jogo | Energia presa em `performance` | Volta ao desativar o Turbo |
| Perfis gravados pela versão anterior | Ignorados pelo falcond | Movidos e aplicados |

## Restauração em casos difíceis

| Conjunto | Aprovados | Casos |
|---|---:|---|
| Escalonador e devolução | 12 de 12 | Mesmo escalonador em outro modo, nenhum antes, padrão da inicialização, falcond removido, falha no meio e nova tentativa |
| Interrupções e escolhas da pessoa | 11 de 11 | Escolha feita com o Turbo ligado, serviço parado por fora, falha já limpa, perfil excluído que não ressurge |
| Registros e partidas | 6 de 6 | Disco cheio ao ativar (recusa, nada alterado) e ao desativar, registro cortado, duas partidas ao mesmo tempo |
| Devolução e reinício | 15 de 15 | Devolver um falcond que caiu, pacote do falcond removido com o Turbo ligado, `scx_loader` desligado antes, registro de outra inicialização, energia escolhida pela pessoa entre duas tentativas |
| falcond já em uso e quedas | 10 de 10 | Turbo pedido com o falcond já ligado, helper morto logo após uma queda, sem provedor de energia, argumentos do escalonador, escalonador que o falcond não conhece |
| Desativar logo após a partida | 11 de 11 | De 0 a 1 segundo depois de o jogo fechar, enquanto o escalonador ainda é descarregado |

Os 65 foram executados com o pacote final, além do desligamento forçado durante a
partida. No primeiro conjunto, a versão anterior a essas correções reprovava em
11 dos 12. Os três últimos nasceram de duas revisões independentes do código do
helper, que não encontraram falha de segurança, e de uma regressão achada pela
repetição dos próprios testes.

## Ciclos automatizados

`cargo xtask turbo-cycles`, só dentro de uma máquina virtual: ativar, abrir o
jogo, confirmar o perfil, fechar, desativar, e comparar serviço, escalonador,
energia, configuração e registros com o estado inicial. Em 10 de cada 11 ciclos
da primeira metade há uma falha ou interferência no meio.

| Medida | Pacote final |
|---|---|
| Ciclos que devolveram a máquina ao estado inicial | 110 de 110 |
| Ativar: mediana, pior caso | 423 ms, 564 ms |
| Jogo reconhecido: mediana, pior caso | 51 ms, 202 ms |
| Desativar: mediana | 318 ms |
| Desativar: pior caso (trocando um escalonador por outro) | 7,3 s |
| Maior pausa do sistema convidado | 10 ms |
| Erros do kernel, unidades com falha | Nenhum |

Em versões de teste anteriores, a troca de escalonador chegou a 10,1 s, perto do
limite de 10 s que o helper dá ao carregador. Em uma máquina mais lenta a tela
pode dizer “Ainda falta restaurar”; “Tentar novamente” conclui.

Falhas e interferências usadas: jogo aberto antes do Turbo; falcond morto em
jogo; Turbo desativado em jogo; duas janelas alternando; configuração salva em
jogo; falcond parado por fora; escalonador iniciado à mão em outro modo;
configuração salva após queda; helper morto ao ativar e ao desativar.

**Vazamento:** nos 110 ciclos finais, um mesmo helper atravessou 48 com 15
descritores e 11 threads do começo ao fim. Em uma versão de teste anterior, com
300 ativações seguidas, descritores (15) e threads (12) não mudaram e a memória
foi de 7,1 a 8,3 MiB, com 1 MiB desse aumento nos primeiros 90 ciclos e 20 KiB
nos últimos 60.

## Pacote

Compilado no contêiner limpo pelo `PKGBUILD` do projeto, com `check()` ativo, a
partir de `cargo xtask package-source`. O arquivo está em `pkgbuild/`, fora do
controle de versão.

| Dado | Valor |
|---|---|
| SHA-256 do pacote | `82ced4dcd12072e11180c19b07d02ffd2d3483fb8857b6e94500d1b884f4b04d` |
| Commit de teste | `b8f494e7719865a791fa5c80a510098fdefa261b`, cópia da árvore de trabalho sobre `abdfac08`; não existe neste repositório |
| Árvore de `bigame-engine/` | `c828136850d8b5a607c527960debf759641b382b` |

Depois do seu commit, `git rev-parse HEAD:bigame-engine` tem de dar esse mesmo
número. Se der outro, o pacote não corresponde mais ao código.

| Verificação | Resultado |
|---|---|
| Dependências de compilação declaradas bastam | Sim |
| Conteúdo, permissões, versões e referências (`package-contents`) | Aprovado |
| `desktop-file-validate`, AppStream | Aprovados |
| `namcap` | Nenhum erro. Avisos: duas pastas de perfis vazias de propósito e dependências que ele não reconhece por serem programas ou serviços |
| Quatro processadores emulados (`legacy-cpu`) | Aprovado, com as recusas de autorização em dois deles |
| Instalação limpa, uso, remoção com o Turbo ligado, reinstalação | 15 de 15 |
| Atualização da `3.0.0-1` publicada, com janela aberta e Turbo ligado | 8 de 8 |
| Reinício com o Turbo ligado | 3 de 3 |
| Devolver ao sistema, voltar à original e atualizar de novo | 10 de 10 |

Na máquina virtual não havia cópia do código nem de `docs/`.

A remoção deixa quatro arquivos: a configuração e os perfis em `/etc/falcond`, o
estado do próprio falcond e o registro da devolução em `/var/lib/bigame-mode`.

## Falhas corrigidas e o que impede a volta

| Falha | Prova permanente |
|---|---|
| Pasta de perfis errada | `falcond_compat`: `the_profile_directory_is_the_one_built_in`; `user_profiles`: `a_profile_moves_only_as_it_could_be_saved` |
| Estado de execução anterior aceito | `status`: `only_the_running_falcond_is_believed` |
| “Aplicado” sem confirmação | `standing`: `a_profile_is_claimed_only_once_falcond_reports_it` |
| “Desligado” com algo pendente | `standing`: `off_with_something_left_is_not_plain_off` |
| Estado desconhecido tratado como sem jogo | `backend`: `an_unknown_status_is_never_no_game` |
| Tarefa antiga religa o serviço | `backend`: `a_waiting_restart_belongs_to_one_run_of_falcond` |
| Escalonador que o falcond não conhece ficava trocado | `before_turbo`: `a_scheduler_falcond_cannot_name_is_known_by_its_list` |
| Escalonador e energia presos | `before_turbo`, `turbo` e `turbo-cycles` |
| Conexão ao D-Bus que não voltava | `bus`: `a_bus_that_comes_late_or_restarts_is_reached` |
| Observador preso ao primeiro arquivo | `watch`: `a_directory_that_comes_and_goes_is_followed` |
| Sugestão de remover o GameMode quebrava jogos | `health`: `gamemode_goes_only_after_the_games_that_call_it` |

## Lacunas

| O que falta | Por que | Como fazer | Risco |
|---|---|---|---|
| FPS, 1% low e consumo em jogos | Sem GPU na VM; instalar o falcond no computador real exige autorização | Protocolo de [05-desempenho.md](05-desempenho.md) | O ganho em jogo é desconhecido |
| Steam, Heroic, Lutris e Faugus reais | Exigem contas e jogos instalados | Um jogo por programa: abrir pela biblioteca e pelo próprio programa, e conferir “Perfil de [jogo] aplicado” | Um formato de lançamento não previsto |
| Programa de jogos aberto antes do Turbo | O processo já aberto não recebe variáveis novas | Reabrir a Steam, ou iniciar pela biblioteca do Big Game Mode. É um limite, não uma falha pendente | O objetivo Silencioso ou Qualidade visual não vale para esse jogo |
| AMD, Intel, NVIDIA, híbrido, V-Cache, FSR 4, lsfg-vk, DMEM | Sem o hardware | Conferir Otimização → Detalhes durante um jogo | Limitado ao recurso; o app o mostra como indisponível |
| Bateria, limite térmico, suspensão real | A VM não os simula | Suspender com o Turbo ligado e um jogo aberto, voltar e desativar | Energia não devolvida |
| Monitores de 60 a 160 Hz e dois monitores | Cálculo testado sem monitor real | Objetivo Silencioso em cada taxa | Limite de quadros inadequado |
| Plasma, Big WindowMaker, Orca | Só sessão Wayland oculta | Abrir, fechar para a bandeja, reabrir e sair | Ícone da bandeja ausente |
| CI no GitHub | Nada foi enviado | Abrir o pull request | A sintaxe `uses: $/…` só foi conferida por ferramentas |
