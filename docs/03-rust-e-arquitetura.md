# Rust, arquitetura e decisões

A descrição técnica dos componentes está em [ARCHITECTURE.md](ARCHITECTURE.md) e
a do limite de privilégio em [SECURITY.md](SECURITY.md), ambas em inglês, como o
código. Este documento registra o que é próprio em Rust, o que continua sendo
externo e por quê, e as decisões tomadas.

## Componentes

| Crate | Papel | Privilégio |
|---|---|---|
| `bigame-core` | Detecção, Turbo, perfis, lançamento, medição, diagnóstico | Nenhum |
| `bigame-ui` | Janela GTK4/libadwaita, bandeja, `--background`, `--diagnostics` | Nenhum; o que exige root é pedido ao helper |
| `bigame-daemon` | Dez métodos no barramento do sistema, iniciado sob demanda | root, dentro do isolamento da unidade systemd |
| `xtask` | Traduções, verificações do pacote, autorização, ciclos do Turbo e sessões de benchmark | Não é instalado pelo pacote |

O falcond é externo e escrito em Zig. O adaptador (`falcond_compat`, `status`,
`standing`, `turbo`) é todo em Rust, e não há um segundo serviço disputando os
mesmos ajustes.

## Comunicação

```text
janela, bandeja ──ação `turbo`──► bigame-core::turbo
                                     │ D-Bus do sistema, Polkit pelo remetente
                                     ▼
                                bigame-daemon ──JobRemoved──► systemd ──► falcond
                                     │                                      │
                          before-turbo.json                     /var/lib/falcond/status
                                                                            │ inotify
janela, bandeja, Detalhes ◄── standing::Standing ◄──────────────────────────┘
```

- A conexão com o barramento é reaberta quando cai ou quando não existia no
  primeiro acesso (`bus.rs`).
- Um pedido ao systemd é acompanhado pelo `JobRemoved` daquele pedido, assinado
  antes de pedir, com espera limitada, e termina com a unidade relida.
- Mudanças feitas por fora (`systemctl stop`, queda, reinício automático) chegam
  por `PropertiesChanged` e `UnitFilesChanged` (`systemd::UnitChanges`).
- Nada disso roda no loop principal do GTK.

## Scripts substituídos

A paridade foi demonstrada antes de remover cada um.

| Removido | Substituto | Como a paridade foi demonstrada |
|---|---|---|
| `locale/extract-strings.py` | `cargo xtask strings [--check]` | Mesmo POT, byte a byte, sobre a mesma árvore: plurais, escapes, macros, `POTFILES.in` |
| `tests/daemon-authorization.sh` | `cargo xtask authorization` | As mesmas recusas por método em barramento privado |
| `.github/scripts/x86-64-isa-report.py` | `cargo xtask isa` | Mesmo relatório para os mesmos binários |
| `.github/scripts/prepare-package-source.sh` | `cargo xtask package-source` | Mesmo tarball e mesma soma SHA-256; no `PKGBUILD` gerado muda só o comentário |
| `.github/scripts/check-package-contents.sh` | `cargo xtask package-contents` | Os dois aprovam o mesmo pacote e extraem a mesma árvore |
| `.github/scripts/legacy-cpu-test.sh` | `cargo xtask legacy-cpu` | As mesmas CPUs e verificações sobre os binários do pacote |
| `bigame-engine/scripts/` (7) e `benchmarks/_arms-hybrid/*.sh` (3) | `cargo xtask bench` | Parcial, veja abaixo |

As tarefas agem sobre a cópia do repositório em que são executadas, não sobre
aquela em que o `xtask` foi compilado. Fora de uma cópia, recusam.

Diferenças do `xtask bench`: uma ferramenta interrompida termina com 130, uma
tecla desconhecida termina com 1 e `lab` apaga o `stdout.log` anterior. **Nunca
foram executados com um jogo real:** `game`, `relaunch`, o caminho NVIDIA, a
tecla enviada por `/dev/uinput` e a troca de escalonador por `pkexec`.

Não resta script próprio em Bash, Python ou JavaScript no repositório.

## Exceções de formato

Permanecem porque a distribuição ou a ferramenta exige o formato: `PKGBUILD` e
`bigame-mode.install`, unidade systemd, política e regras D-Bus, Polkit,
`.desktop`, AppStream, CSS, catálogos gettext e os workflows YAML. Os passos dos
workflows chamam `cargo xtask`. O `.install` contém só o que o pacman exige que
rode nesse momento.

## Programas externos

Todos são chamados com argumentos separados. Não há `sh -c` no código que é
instalado; `sh`, `sleep` e `dbus-daemon` aparecem somente em testes.

| Programa | Para quê | Por que não uma biblioteca |
|---|---|---|
| `curl` | Informações dos jogos e download do OptiScaler: só HTTPS, com limite de tempo e tamanho | Já é dependência do pacman; evita embutir TLS e certificados |
| `bsdtar` | Listar e extrair o OptiScaler, depois de conferir SHA-256 e a listagem | Também do pacman; não há leitor 7z entre as dependências |
| `journalctl -o json` | Página de registros e detecção de falhas | Interface estável do journal, com filtros |
| `nmcli`, `resolvectl` | Ler e, a pedido, trocar o DNS da conexão | Funções opcionais; `nmcli` aplica a autorização da pessoa |
| `ping`, `tc` | Latência e fila de rede, somente leitura | ICMP exige privilégio que o `ping` já tem |
| `pacman -Sp` | Saber se um pacote existe nos repositórios antes de sugerir | Consulta; nunca instala |
| `flatpak`, `steam`, `systemd-run` | Abrir o jogo pelo programa dono dele | É o próprio lançamento |
| `gamescope --help`, `lsfg-vk-cli` | Descobrir as opções da versão instalada | Único contrato publicado por eles |
| `kscreen-doctor`, `xrandr` | Taxa de atualização da tela principal | Opcionais; sem eles o limite é 60 |

`systemctl` não é mais usado pelo aplicativo: o estado do serviço vem do D-Bus
do systemd.

## `unsafe`

Restrito a chamadas da libc ou do driver, cada bloco com a condição que o torna
válido:

- `processes.rs`, `running.rs`, `steam.rs`, `launcher.rs`, `launchers.rs`: UID,
  `pidfd`, sinais e grupo do processo.
- `watch.rs`: inotify.
- `gpu_telemetry.rs`: NVML carregada em tempo de execução, o maior trecho.
- `logs.rs`, `diagnostics.rs`, `systemd.rs`, `text.rs`: relógio, data e
  separador decimal da localidade.
- `graphics/transaction.rs`, `graphics/optiscaler.rs`: `flock`.
- `health.rs`, `paths.rs`: permissão de acesso e diretório pessoal.

## Dependências

Nenhuma dependência nova no que é instalado. `xtask` usa só as do workspace mais
`tempfile`, que já servia aos testes. O recurso `sync` do Tokio foi ligado no
core para o `watch` do estado do falcond.

## Compatibilidade preservada

- Rust 1.88 como mínimo, x86-64 básico no pacote.
- Os dez métodos do helper mantêm nome e assinatura.
- Identificadores de preset `Fastest`, `Quiet`, `Pretty` e os nomes antigos.
- Perfis, `settings.toml`, `video.toml`, diário do Booster e backups de AI
  Graphics são lidos no mesmo formato. Perfis na pasta errada são movidos, não
  recriados.

## Decisões

| Decisão | Motivo |
|---|---|
| O serviço do falcond continua sendo a única chave do Turbo | Uma chave própria poderia dizer “desligado” com o falcond rodando |
| `before-turbo.json` pertence ao helper, não à janela | Só ele inicia e para o serviço, e sobrevive ao fechamento do aplicativo |
| O escalonador que já estava carregado continua ou volta, no mesmo modo | A escolha é da pessoa |
| O registro tem duas partes, energia e escalonador, e cada uma sai quando volta | Uma falha em uma delas não faz a outra ser desfeita de novo depois, sobre uma escolha da pessoa |
| Sem gravar o registro, o Turbo não liga | Um desligamento sem registro não teria como devolver nada |
| O estado do serviço vem por sinais do systemd, com uma releitura por minuto | A releitura a cada 10 s acordava o processo em repouso e mostrava a mudança tarde; veja [05-desempenho.md](05-desempenho.md) |
| Um registro de outra inicialização devolve a energia | O `power-profiles-daemon` guarda o perfil entre reinícios, e um desligamento forçado não avisa ninguém |
| Campo numérico próprio no lugar de `AdwSpinRow` | O do libadwaita 1.10 não aparece na árvore de acessibilidade |
| GameMode é avisado, nunca removido | Um `gamemoderun` nas opções da Steam impediria o jogo de abrir |
