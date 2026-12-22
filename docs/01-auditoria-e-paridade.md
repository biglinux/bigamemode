# Auditoria e paridade

## Ponto de partida

| Item | Valor |
|---|---|
| Repositório | `ruscher/bigamemode` (origin), `biglinux/bigamemode` (upstream) |
| Branch | `dev-ruscher` |
| Commit original | `abdfac08c3b234f8794b38277d1bf5e883380bef`, versão declarada 3.0.0 |
| Referência do pedido | `587ce994`, anterior; todos os caminhos foram conferidos no commit acima |
| Computador de desenvolvimento | Manjaro, Linux 6.18, `bigame-mode 2.3.2-1` instalado, **sem falcond**. Nada foi instalado nem alterado nele |
| Máquina virtual | BigLinux/Manjaro, 4 núcleos, 3 GB, systemd 262, D-Bus, Polkit, falcond 2.0.14, `scx_loader`, power-profiles-daemon 0.30, renderização por software |
| Falhas preexistentes | `cargo fmt --check`: uma diferença em `processes.rs`. Clippy: só `assert_is_empty`, que o CI já libera. Testes: 1.065 aprovados, 1 ignorado |

As mudanças estão na árvore de trabalho e não foram enviadas a nenhum servidor.
Os resultados estão em [06-testes-e-regressoes.md](06-testes-e-regressoes.md); o
que falta, em [00-plano-e-progresso.md](00-plano-e-progresso.md).

## Como ler a matriz

**Evidência:** `A` teste automatizado; `V` executado na máquina virtual com os
serviços reais; `S` serviço ou CPU simulados; `–` não executado. Nada aqui é
validação em hardware físico.

**Resultado:** aprovado, parcial (parte do caminho sem evidência) ou bloqueado
(falta ambiente ou autorização).

## Totais

| Aprovadas | Parciais | Bloqueadas | Reprovadas | Não aplicáveis |
|---:|---:|---:|---:|---:|
| 37 | 9 | 1 | 0 | 0 |

A matriz **não está 100 % aprovada**: as 10 restantes dependem de lançadores,
placas de vídeo e ambientes gráficos reais.

## Matriz de funções

### Turbo, falcond e restauração

| Função | Código | Observado no original | Mudança | Prioridade | Evidência | Resultado |
|---|---|---|---|---|---|---|
| Ligar o Turbo | `turbo.rs`, `backend.rs` | Cerca de 2,4 s fixos; sucesso sem confirmação do serviço | Acompanha o pedido ao systemd | P1 | A V | Aprovado |
| Desligar o Turbo | idem | Escalonador e, após falha, energia ficavam alterados | `before-turbo.json` | P0 | A V | Aprovado |
| Perfil do jogo aplicado | `profiles.rs`, `falcond_compat.rs`, `user_profiles.rs` | Gravado onde o falcond do BigLinux não lê | Pasta lida do binário; perfis movidos | P1 | A V | Aprovado |
| Estado único em todas as telas | `standing.rs` | Cada tela com sua leitura | `Standing` e `Headline` | P1 | A V | Aprovado |
| Estado confiável | `status.rs`, `watch.rs` | Aceitava arquivo de execução anterior | Só o escrito pela execução atual | P1 | A V | Aprovado |
| Configuração durante a partida | `backend.rs` | Estado desconhecido tratado como “sem jogo” | Adia; tarefa antiga é descartada | P0 | A V | Aprovado |
| Unidade mascarada | `backend.rs`, `turbo.rs` | Erro genérico | Respeita; Turbo parcial | P1 | A V | Aprovado |
| CPU incompatível (SIGILL) | `systemd.rs`, `isa.rs` | Já tratado | Revalidado | P1 | A S | Aprovado |
| falcond ausente | `turbo.rs` | Já tratado | Texto “Ajustes gerais ativos” | P1 | A V | Aprovado |
| Devolver ao sistema | `backend.rs` | Apagava o registro antes de confirmar | Só apaga depois; repetível | P0 | A V | Aprovado |
| Desligamento forçado durante a partida | `before_turbo.rs` | Energia presa em `performance` | Devolvida ao desativar o Turbo | P0 | A V | Aprovado |
| Ação de cada estado | `standing.rs`, `home.rs` | Sem caminho para o diagnóstico ou a solução | “Ver ajustes ativos”, “Ver diagnóstico”, “Ver como resolver” | P2 | V | Aprovado |
| Leitura ainda não feita | `widgets/status.rs` | Detalhes e Visão geral diziam “Desligado” | “Verificando…” | P1 | V | Aprovado |
| Relógio da partida | `home.rs` | Congelava em um valor errado atrás do jogo | Some sem foco e volta certo | P2 | V | Aprovado |
| Restauração pendente | `home.rs` | “Tentar novamente” ligava o Turbo | Só restaura | P0 | A V | Aprovado |
| Reconexão ao D-Bus | `bus.rs` | Primeira falha era definitiva | Reabre a conexão | P1 | A | Aprovado |
| Registro que não pode ser gravado | `before_turbo.rs` | Não guardava energia nem escalonador | Recusa ligar, com a causa, sem alterar nada | P0 | V | Aprovado |
| Diário do Booster | `booster/journal.rs` | Correto; recusa de diário danificado reforçada | Ajuste pontual | P0 | A V | Aprovado |
| Dois jogos ao mesmo tempo | falcond | Fila do próprio falcond | – | P1 | A V | Aprovado |
| Vários usuários | `before_turbo.rs` | – | Um registro por máquina, no helper | P1 | A | Parcial |

### Jogos

| Função | Código | Evidência | Resultado | Observação |
|---|---|---|---|---|
| Biblioteca Steam, Heroic, Lutris, Faugus e menu | `games.rs`, `library.rs` | A | Parcial | “Nenhum jogo encontrado” na primeira abertura foi corrigido (P1). Lançadores reais não testados |
| Busca, filtros e capas | `profiles.rs` (UI) | A V | Aprovado | |
| Detecção do jogo em execução | `running.rs` | A V | Parcial | 49 testes com árvores de processos; na VM, um processo de teste e o falcond real |
| Abrir pela biblioteca | `launcher.rs` | A V | Aprovado | |
| Opções da Steam e do Heroic | `steam.rs`, `heroic_launch.rs` | A | Parcial | Formato e preservação testados; Steam real não |
| Perfis: criar, editar, assistente, excluir | `profiles.rs`, `profile_wizard.rs` | A V | Aprovado | Comentários e campos desconhecidos preservados |
| Compatibilidade, anti-cheat e jogadores | `game_info/` | A S | Aprovado | Respostas gravadas; nenhuma consulta real nesta auditoria |
| Funcionamento sem rede e privacidade | `game_info/` | A | Aprovado | |
| Registro de falhas do jogo | `game_crash.rs` | A | Aprovado | |

### Otimização e gráficos

| Função | Código | Evidência | Resultado | Observação |
|---|---|---|---|---|
| Objetivos `Fastest`, `Quiet`, `Pretty` e nomes antigos | `turbo_preset.rs` | A V | Aprovado | Efeito visual e no consumo não medido |
| Um só limitador de quadros | `turbo_preset.rs`, `graphics/rules.rs` | A | Aprovado | |
| Gamescope, MangoHud, vkBasalt, Wine FSR | `gamescope.rs`, `mangohud.rs`, `vkbasalt.rs` | A | Parcial | Montagem dos comandos; sem GPU |
| lsfg-vk | `fg.rs` | A | Parcial | Exige `Lossless.dll` da pessoa |
| AI Graphics (OptiScaler) | `graphics/` | A | Parcial | Backup, restauração e reparo em arquivos de teste |
| Recusa em jogos com anti-cheat | `graphics/scan.rs`, `plan.rs` | A | Aprovado | |
| Recomendações | `recommend.rs`, `health.rs` | A V | Aprovado | GameMode em uso agora é detectado antes de sugerir a remoção |
| Rede e DNS | `network.rs`, `dns_config.rs` | A | Parcial | Troca real de DNS não executada |
| Programas em segundo plano | `processes.rs` | A | Aprovado | |
| V-Cache, NVIDIA, AMD, híbridos | `vcache.rs`, `gpu_telemetry.rs`, `hardware.rs` | A | Bloqueado | Sem o hardware |

### Aplicativo

| Função | Código | Evidência | Resultado | Observação |
|---|---|---|---|---|
| Telemetria | `views/telemetry.rs` | A V | Aprovado | Leitura para ao sair da página |
| Relatórios, falhas e registros | `views/records/`, `logs.rs` | A V | Aprovado | |
| Medir neste jogo | `benchmark/measure.rs`, `measure_dialog.rs` | A V | Aprovado | Reescrito: compara Turbo desligado e ligado |
| Bandeja | `tray.rs` | A V | Parcial | Estados conferidos; Plasma real pendente |
| Segundo plano, notificações, uma instância | `app.rs` | V | Aprovado | |
| `--diagnostics`, `--network`, `--restore-all-graphics` | `main.rs` | A V | Aprovado | `--restore-all-graphics` só sem jogos alterados |
| Traduções (29 catálogos) | `locale/` | A | Aprovado | 2.206 mensagens em cada catálogo, nenhuma pendente |
| Métodos do helper | `bigame-daemon/src/main.rs` | A V | Aprovado | Recusa por método em barramento privado |

### Funções que a documentação não citava

`--restore-all-graphics` e `--diagnostics --network` na linha de comando;
`Ctrl+Q` para sair; substituição de uma versão antiga ainda aberta; perfis com
script preservados e nunca escritos pelo aplicativo.

## Referências externas conferidas em 22/12/2026

| Projeto | Revisão | No BigLinux/Manjaro | Decisão |
|---|---|---|---|
| [falcond](https://github.com/PikaOS-Linux/falcond) | v2.0.14 (02/08/2026), `98f92fb0` | 2.0.14 | Adotar. Código lido; contrato em [02-falcond.md](02-falcond.md) |
| [falcond-profiles](https://github.com/PikaOS-Linux/falcond-profiles) | `2c521cbe` | – | Adotar sem alterar |
| [scx](https://github.com/sched-ext/scx) | v1.1.5 (24/11/2026) | scx-scheds 1.1.5, scx-tools 1.2.0 | Manter, só por meio do `scx_loader` |
| [Proton](https://github.com/ValveSoftware/Proton) | proton-11.0-3 (24/11/2026) | Pela Steam | Manter. `FSR4_UPGRADE` não aparece no README nem no script do Proton 11: **não confirmado** nessa versão |
| [DXVK](https://github.com/doitsujin/dxvk) | v3.2.1 (08/12/2026) | Pelo Proton | Manter. `DXVK_CONFIG` e as três chaves `maxFrameRate` continuam válidas |
| [VKD3D-Proton](https://github.com/HansKristian-Work/vkd3d-proton) | v3.2 (04/12/2026) | Pelo Proton | Manter. `VKD3D_FRAME_RATE` continua válida |
| [MangoHud](https://github.com/flightlessmango/MangoHud) | v0.8.4 (27/05/2026) | 0.8.4 | Manter |
| [Gamescope](https://github.com/ValveSoftware/gamescope) | `f4e3e13c` | 3.17.1 | Manter. Opções lidas da versão instalada |
| [GameMode](https://github.com/FeralInteractive/gamemode) | 1.8.2 (19/08/2024) | 1.8.2 | Descartar a integração: disputa os mesmos ajustes |
| power-profiles-daemon | 0.30 | 0.30 | Manter |
| GTK, libadwaita | 4.24.2, 1.10.0 | iguais | Manter o mínimo 4.14 e 1.7. `@accent_color` ficou preto nessa versão: trocado por `var(--accent-color)` |
