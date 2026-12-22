# falcond: causas, estados e restauração

Big Game Mode não ajusta o sistema durante a partida: quem faz isso é o
[falcond](https://github.com/PikaOS-Linux/falcond). Este documento registra por
que o Turbo parecia instável, o que foi provado ou descartado, e o contrato que
o código segue agora. A visão geral está em
[ARCHITECTURE.md](ARCHITECTURE.md); a segurança do helper, em
[SECURITY.md](SECURITY.md).

Tudo aqui foi observado com o **falcond 2.0.14 real** em uma máquina virtual
BigLinux/Manjaro com systemd, D-Bus, Polkit, `scx_loader` e
`power-profiles-daemon`. Original: commit `abdfac08`. Nenhum teste privilegiado
foi feito no computador pessoal.

## A causa principal

**O perfil do jogo era gravado em uma pasta que o falcond do BigLinux não lê.**

A pasta de perfis do usuário é uma constante escolhida quando o falcond é
compilado. O pacote do BigLinux lê `/etc/falcond/profiles/user`; uma compilação
comum lê `/usr/share/falcond/profiles/user`. O Big Game Mode gravava sempre na
segunda. O serviço ligava, a tela dizia que estava ativo, e o perfil salvo nunca
era aplicado. O README do falcond cita só um dos caminhos, o que escondia o
problema.

Agora o caminho é lido do próprio binário instalado (`falcond_compat::Build`), e
os perfis que ficaram na pasta errada são movidos para a certa quando o helper
inicia ou o Turbo é ligado. Só é movido o arquivo que o próprio Big Game Mode
poderia ter gravado; um perfil com script fica onde está e é registrado no log.

## Causas comprovadas

Cada linha tem um roteiro que falha no original e passa na versão corrigida.

| # | O que acontecia no original | Causa | Correção |
|---|---|---|---|
| S1 | O jogo abre e o perfil salvo não é aplicado | Pasta de perfis errada (acima) | `profiles::user_dir`, `user_profiles::settle` |
| S2 | Turbo desligado, mas o escalonador de CPU do falcond continua carregado | O falcond não descarrega ao parar o escalonador da configuração geral | O helper registra o que havia antes (`before-turbo.json`) e devolve ao desligar |
| S3 | Turbo desligado e energia presa em `performance` | falcond morto durante a partida: o systemd o reinicia, e ele registra o valor já alterado como o original | O mesmo registro, com comparação do valor atual antes de desfazer |
| S4 | “Turbo desligado” quando o serviço ainda não tinha parado, ou erro em serviço lento | Espera fixa em vez do resultado do pedido ao systemd | Assina `JobRemoved` antes do pedido, acompanha aquele pedido e relê a unidade |
| S10 | A energia fica em `performance` depois de o computador desligar à força durante a partida, mesmo com o Turbo desativado | O `power-profiles-daemon` guarda o perfil entre reinícios, e nada informa que ele era do jogo | O registro sabe de qual inicialização veio. Se o computador reiniciou, desativar o Turbo devolve o perfil anterior |
| S11 | O escalonador que a pessoa usava voltava em outro modo, ou não voltava | O `scx_loader` responde “sucesso” a um pedido de início com outro escalonador ativo, sem trocar nada; e modo e argumentos não eram guardados | O registro guarda modo e argumentos, o escalonador atual é parado antes e o resultado é relido |
| – | Falha ao gravar o registro não impedia o Turbo de ligar | O erro ia só para o log | Sem registro, o Turbo não liga e diz por quê |
| – | Devolver ao sistema dizia “pronto” com parte ainda alterada | O resultado da restauração não era conferido | Falha com a causa, mantém o registro e pode ser repetido |
| – | falcond removido com o Turbo ligado deixava energia e escalonador alterados, continuava em execução e voltava sozinho ao ser reinstalado | A restauração dependia do arquivo do serviço existir | O helper para o processo que restou, retira o link de inicialização e restaura pelo registro |
| – | Devolver um falcond que caiu durante a partida deixava a energia em `performance` | Só se restaurava com o serviço parado, e ele já tinha voltado | Um falcond que caiu é parado, o que ele deixou é devolvido e só então ele é ligado de novo |
| – | Com um falcond que já estava ligado, trocar o escalonador na configuração deixava o antigo carregado | Não havia registro do que ele encontrou | O registro é criado antes de gravar a configuração nova |
| – | Com o falcond já ligado antes do Turbo, uma queda em jogo deixava a energia presa | Nada era registrado, porque o serviço não chegava a ser iniciado pelo app | O registro é criado também nesse caso, se nenhum jogo estiver aberto |
| – | O helper morto logo depois de uma queda do falcond esquecia a queda | Ela só existia na memória | É gravada antes de parar o serviço |
| – | Sem nenhum serviço de energia, devolver o falcond falhava para sempre | A leitura sem resposta contava como pendência | Se o serviço de energia não existe mais, não há o que devolver |
| – | Depois da primeira partida, o escalonador da pessoa perdia os argumentos, ou não voltava | O falcond guarda só nome e modo, e descarrega o que não conhece (`eevdf`, por exemplo) | O helper compara com o registro ao desativar o Turbo e completa a devolução |
| – | Com o `scx_loader` desativado, o Turbo o deixava ligado, com o escalonador padrão dele | O falcond o liga ao pedir um escalonador | O registro guarda se ele estava parado, e ele volta a parar |
| – | Ligar o Turbo levava cerca de 2,4 s sempre | Pausas fixas e releitura por tentativa | Espera por evento: cerca de 0,4 s |
| – | O aplicativo não se recuperava se abrisse antes do barramento | A primeira falha de conexão ficava guardada para sempre (`OnceLock<Option<…>>`) | `bus.rs` abre de novo quando a conexão cai ou não existia |
| – | O estado mostrado vinha do arquivo de uma execução anterior | O arquivo de estado era aceito sem saber quem o escreveu | Só vale o estado escrito depois do início **daquela** execução do serviço (`InvocationID` e horário monotônico) |
| – | Janela, bandeja e Detalhes discordavam | Cada tela fazia sua própria leitura | Uma leitura única e tipada: `standing::Standing` |
| – | Um `systemctl stop falcond` ou uma queda levava até 10 s para aparecer | Releitura por tempo | Sinais do systemd (`UnitChanges`): cerca de 0,3 s, e menos despertares em repouso |

## Hipóteses examinadas

| Hipótese do pedido de trabalho | Resultado |
|---|---|
| Observador preso ao arquivo temporário quando o persistente aparece depois | Confirmada. O observador segue os diretórios e reavalia a origem quando ela surge, some ou é substituída |
| Estado antigo aceito como prova de ativação após 3 s | Confirmada. Sem estado daquela execução a tela diz “Aguardando confirmação”, por até 10 s, e depois trata como falcond sem resposta |
| Salvar durante a partida com estado ausente reinicia o serviço | Confirmada como risco. Estado desconhecido nunca é “sem jogo”: a mudança espera |
| Tarefa antiga religa o serviço depois de desligar | Confirmada como risco. A espera pertence a uma execução do serviço e é descartada se ela terminar |
| Pedido aceito pelo systemd que falha depois | Confirmada. O registro de controle só é apagado depois de confirmar a devolução, e uma nova tentativa continua de onde parou |
| `falcond.service is still failed; not disabled` | O tratamento já existia e foi validado: a causa é lida antes de limpar a falha |
| O Turbo acende e apaga segundos depois | Não reproduzido neste commit. Com um falcond que morre por SIGILL ao iniciar ou 1,5 s depois, o original já recusa e não deixa nada alterado; a versão nova faz o mesmo. O que ficava alterado depois de uma queda era a energia (S3) |
| Alternância rápida entre janela e bandeja | As duas usam a mesma ação, que fica indisponível durante a troca |

## O que o usuário vê

`standing::Headline` é a única fonte das frases da tela inicial, da bandeja, de
Detalhes e do diagnóstico.

| Estado | Condição | Frase em pt-BR |
|---|---|---|
| `TurboOff` | Serviço parado e nada pendente | Ative o Turbo para usar os perfis dos seus jogos. |
| `Changing` | O systemd está entre dois estados | Aguardando confirmação |
| `ReadyWaiting` | Serviço ativo, sem jogo | Turbo pronto. Abra um jogo normalmente. |
| `AwaitingProfile` | Jogo aberto, perfil ainda não confirmado | Jogo detectado. Aguardando o perfil. |
| `Optimizing` | O falcond **informa** o perfil do jogo | Perfil de [jogo] aplicado |
| `GameWithoutProfile`, `ProfileNotApplied` | Jogo aberto e o falcond informa outra coisa | Diz qual perfil valeu, ou por que o do jogo não valeu |
| `Partial` | falcond ausente, incompatível ou bloqueado pelo administrador | Ajustes gerais ativos. Perfis por jogo indisponíveis. |
| `RestorePending` | Turbo desligado e algo ainda alterado | Ainda falta restaurar: [ajuste] |
| `FalcondSilent`, `FalcondFailed`, `TurboUnreadable` | Serviço sem resposta, com falha, ou systemd sem resposta | Causa e próximo passo |

“Aplicado” aparece somente quando o falcond confirma. Serviço ativo, perfil
salvo e jogo detectado não bastam.

## Contrato por versão

| Assunto | falcond 2.0.14 |
|---|---|
| Nome no D-Bus | Não tem. O estado vem de arquivo |
| Estado | `/var/lib/falcond/status`, com cópia em `/tmp/falcond_status`. Aceito apenas se for arquivo regular do root, dentro do limite de tamanho, aberto sem seguir links e sem bloquear |
| Configuração geral | `/etc/falcond/config.conf` |
| Pasta de perfis do usuário | Lida do binário instalado |
| Recarregar (SIGHUP) | Perfis. Relê a configuração geral, mas não aplica as chaves abaixo |
| Exige reinício | `enable_performance_mode`, `scx_sched`, `scx_sched_props`, `vcache_mode` da configuração geral |
| Reconhecimento | Nome do arquivo em `argv[0]`, separado por `/` e `\` |
| DMEM | Lido do bloco de estado do 2.0.14; “desconhecido” em versões anteriores |
| Antes do 2.0.3 | Não reconhece jogo cuja thread principal mudou de nome; a tela diz isso |

Se uma mudança exige reinício e há um jogo aberto, ela é salva e vale para a
próxima partida. Se o serviço está parado, continua parado.

## Restauração

São três momentos diferentes:

1. **O jogo fecha.** O falcond devolve o que o perfil mudou. O Turbo continua pronto.
2. **O Turbo é desligado.** Nesta ordem: o falcond para (e devolve o que é da
   partida), o helper devolve energia e escalonador, o Booster desfaz o diário
   dele, o preset sai da sessão.
3. **Devolver ao sistema, ou remover o pacote.** O serviço volta a estar
   habilitado ou não, e rodando ou não, como antes do primeiro uso.

Regras:

- A intenção é gravada antes de cada mudança. O registro só é apagado quando a
  devolução foi confirmada.
- Antes de desfazer, o valor atual é comparado com o que o Turbo aplicou. Se
  alguém o mudou depois, a escolha dessa pessoa fica.
- O relatório ao desativar diz qual perfil de energia voltou e o que ainda falta.
- O escalonador que já estava carregado quando o Turbo foi ligado **continua ou
  volta**, com o mesmo modo e os mesmos argumentos. O original o descarregava.
- Se o jogo não chegou a ser confirmado, a tela inicial oferece “Ver
  diagnóstico”; com o perfil aplicado, “Ver ajustes ativos”; sem perfis por
  jogo, “Ver como resolver”.
- Falhou algo? A tela diz o que falta e oferece “Tentar novamente”, que não
  liga o Turbo.

## Conflitos com outros programas

| Encontrado | O que o app faz |
|---|---|
| GameMode ou `lib32-gamemode` com o falcond | Avisa que dois programas salvam e restauram os mesmos ajustes. Se algum jogo da Steam ou do Heroic chama `gamemoderun`, orienta a tirá-lo das opções de inicialização **antes** de remover o pacote: sem ele o jogo não abriria. Nada é removido pelo app |
| `tuned-ppd`, `tlp-pd`, TLP, TuneD | Reconhecidos como o provedor de energia da máquina. O app não recomenda trocar |
| Unidade mascarada | Respeitada. O Turbo aplica só os ajustes gerais e diz por quê |

## Limites conhecidos

- Depois de um desligamento forçado durante a partida, a energia fica em
  `performance` até o Turbo ser desativado: o falcond, ao voltar com o sistema,
  toma esse valor como o normal.
- Se o computador reiniciou com o Turbo ativo e a pessoa escolheu `performance`
  depois disso, desativar o Turbo volta ao perfil de antes dele. Os dois casos
  deixam o mesmo rastro.
- Um escalonador que leva mais de 10 s para carregar pode aparecer como
  restauração pendente. “Tentar novamente” conclui.
- Um `before-turbo.json` ilegível é tratado como inexistente: o Turbo desliga,
  mas o que ele guardava não é devolvido sozinho.
- Com um `game-backend.json` ilegível, “Devolver ao sistema” falha e diz isso: o
  app não adivinha como o falcond estava.
- Um escalonador iniciado fora do `scx_loader` impede o do falcond de carregar.
  Ele é mantido, mas desativar o Turbo pode levar uns 15 s.
- O falcond guarda o escalonador que viu ao iniciar. Se a pessoa escolher outro
  com o Turbo ligado, ele o troca de volta quando a partida seguinte termina.
- Depois de uma queda do falcond, um escalonador escolhido com o Turbo ligado
  também é desfeito ao desativar: ele deixa o mesmo rastro que o de um jogo.
- Se a pessoa habilitar o `scx_loader` com o Turbo ligado, ele para ao desativar
  e volta na próxima inicialização.
- Com o `scx_loader` mascarado ou removido no meio do uso, a devolução do
  escalonador fica pendente até reiniciar o computador.
- Depois de reiniciar com o Turbo ligado, se o escalonador padrão do sistema for
  o mesmo do falcond, ele pode ficar no modo do falcond até a inicialização
  seguinte.
- Se o perfil de energia não pôde ser lido ao ativar, ele não é devolvido.
- Trocar o pacote do falcond por outro com pasta de perfis diferente, com o
  serviço rodando, só vale depois de reativar o Turbo.
- Se o falcond não reiniciar depois de salvar a configuração, a falha fica só no
  log do helper; a tela mostra o estado do serviço, não a origem.
- O systemd não muda os links de uma unidade mascarada. Se o administrador
  mascarar o falcond com o Turbo ligado, devolver o controle mantém o link de
  inicialização: ao retirar a máscara, use `systemctl disable falcond`.
