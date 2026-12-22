# Entrega e reversão

Escrito para quem vai compilar, instalar e testar esta versão antes de publicar.
Os comandos partem da raiz do repositório.

> [!IMPORTANT]
> `pkgbuild/PKGBUILD` baixa o código de `biglinux/bigamemode`. Rodar `makepkg`
> sem definir `BIGAME_SOURCE` testa **outro código**, não este.

## Compilar o pacote desta cópia

O pacote só inclui o que estiver em um commit.

```bash
cd pkgbuild
PKGEXT=.pkg.tar.zst \
    BIGAME_SOURCE="git+file://$(cd .. && pwd)#branch=$(git branch --show-current)" makepkg -sf
```

Confira o código usado antes de aceitar o resultado. Os dois números têm de ser
iguais:

```bash
git rev-parse HEAD
git -C src/bigame-mode rev-parse HEAD
```

O caminho usado pelo CI, com soma SHA-256 da fonte:

```bash
cd bigame-engine
cargo xtask package-source ~/pacote-de-teste
(cd ~/pacote-de-teste && PKGEXT=.pkg.tar.zst makepkg -s --cleanbuild)
```

`PKGEXT` só fixa o nome usado abaixo: há instalações em que o makepkg gera
`.pkg.tar`, sem compressão.

## Conferir e instalar

```bash
(cd bigame-engine && cargo xtask package-contents ../pkgbuild/bigame-mode-3.1.0-1-x86_64.pkg.tar.zst /tmp/conteudo)
sudo pacman -U pkgbuild/bigame-mode-3.1.0-1-x86_64.pkg.tar.zst
```

### falcond

O Turbo precisa do falcond para aplicar o perfil de cada jogo:

```bash
sudo pacman -S --needed falcond falcond-profiles
```

- **O falcond entra em conflito com o GameMode (`gamemode`).** O pacman pergunta
  se pode removê-lo e, por padrão, responde não. Antes de aceitar, confira em
  **Otimização → Visão geral** se algum jogo o usa: a opção de lançamento
  `gamemoderun` impede esse jogo de abrir depois da remoção.
- **“Alvo não encontrado: falcond”:** o espelho configurado não tem o pacote. Ele
  está em `https://repo.biglinux.com.br/stable/$arch`.

Um Big Game Mode já aberto continua sendo o antigo até ser aberto de novo.

## Teste rápido, cinco minutos

1. Abra o **Big Game Mode**. A tela inicial diz “Ative o Turbo para usar os
   perfis dos seus jogos.”
2. Clique em **Ativar Turbo**. Em cerca de meio segundo: “Turbo pronto. Abra um
   jogo normalmente.”
3. Em **Jogos**, crie um perfil para um jogo e abra-o pelo programa de sempre
   (Steam, Heroic, Lutris). A tela inicial passa a dizer “Perfil de [jogo]
   aplicado”.
4. Feche o jogo. O Turbo continua pronto.
5. Desative o Turbo e confira que nada ficou alterado:

```bash
systemctl is-active falcond                      # inactive
powerprofilesctl get                             # o perfil de antes
cat /sys/kernel/sched_ext/state                  # disabled, ou o de antes
sudo ls /var/lib/bigame-mode/before-turbo.json   # não existe
```

Se o passo 3 não acontecer, abra **Otimização → Detalhes** e copie o relatório,
ou use `bigame-ui --diagnostics`.

## Voltar ao normal

| Situação | O que fazer |
|---|---|
| Desfazer o que o Turbo aplicou | **Voltar ao normal**, na tela inicial |
| “Ainda falta restaurar: …” | **Tentar novamente**. Não liga o Turbo |
| Devolver o falcond como era antes do aplicativo | **Configurações → Devolver** |
| Jogos alterados pela AI Graphics | `bigame-ui --restore-all-graphics`, com os jogos fechados |
| O computador desligou durante a partida | Desative o Turbo; o registro devolve a energia de antes. Ative de novo se quiser continuar |

Pelo terminal, sem o aplicativo:

```bash
busctl call com.biglinux.BiGameMode /com/biglinux/BiGameMode \
    com.biglinux.BiGameMode SetGameBackend b false
powerprofilesctl set balanced
```

## Voltar à versão anterior ou remover

Só para desfazer a instalação. Quem acabou de instalar não roda estes comandos.

```bash
bigame-ui --restore-all-graphics          # antes, com os jogos fechados
sudo pacman -U /var/cache/pacman/pkg/bigame-mode-VERSÃO-x86_64.pkg.tar.zst
sudo pacman -R bigame-mode                # ou remover de vez
```

Remover devolve o falcond ao estado em que foi encontrado. Se algo não puder ser
devolvido, a causa fica em `journalctl -u bigame-daemon`. Os perfis dos jogos
ficam na pasta do falcond, e as configurações pessoais ficam em
`~/.config/bigame-mode`.

Depois de voltar para a versão original, os perfis continuam em
`/etc/falcond/profiles/user`, onde o falcond do BigLinux os lê. A versão original
não os mostra na lista, porque procura em outra pasta.

## Recuperar uma falha

```bash
systemctl status falcond bigame-daemon
journalctl -b -u falcond -u bigame-daemon
journalctl -b -t bigame-ui
```

- **`status=4/ILL`**: o falcond instalado foi compilado para um processador mais
  novo. Veja [CPU-COMPATIBILITY.md](CPU-COMPATIBILITY.md).
- **`masked`**: um administrador bloqueou o serviço. O Turbo aplica só os
  ajustes gerais. Para liberar: `sudo systemctl unmask falcond.service`.
