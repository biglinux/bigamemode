# Telas e acessibilidade

O objetivo é que a pessoa ative o Turbo e abra o jogo, sem precisar conhecer
nenhum ajuste. As seis áreas continuam as mesmas: Início, Jogos, Otimização,
Telemetria, Histórico e Configurações.

## Antes e depois

À esquerda, a versão original; à direita, esta. De cima para baixo: desligado,
jogo com perfil aplicado e falcond bloqueado pelo administrador. No último caso
o original não dizia nada depois do clique.

![Tela inicial em três estados, original e nova](screenshots/antes-depois.png)

## Uma ação para cada estado

| Estado | O que a tela diz | Ação oferecida |
|---|---|---|
| Desligado | Ative o Turbo para usar os perfis dos seus jogos. | **Ativar Turbo** |
| Pronto | Turbo pronto. Abra um jogo normalmente. | **Abrir biblioteca** |
| Jogo com perfil | Perfil de [jogo] aplicado | **Ver ajustes ativos** |
| Jogo sem confirmação | Jogo detectado. Aguardando o perfil. | **Ver diagnóstico** |
| Parcial | Ajustes gerais ativos. Perfis por jogo indisponíveis. | **Ver como resolver** |
| Restauração incompleta | Ainda falta restaurar: [ajuste] | **Tentar novamente** |

“Ver ajustes ativos” e “Ver diagnóstico” abrem Otimização → Detalhes no modo
avançado e a Visão geral no modo simples, onde Detalhes não aparece.

## O que mudou nas telas

- O estado tem palavra, ícone e cor. Nenhuma informação depende só da cor.
- O botão do Turbo diz o que o clique faz: “Ativar Turbo” ou “Desativar Turbo”.
- Os objetivos são “Desempenho”, “Silencioso” e “Qualidade visual”, cada um com
  uma linha sobre o custo.
- Enquanto uma leitura não termina, os estados dizem “Verificando…”. Antes
  diziam “Desligado”, mesmo com tudo ligado.
- O tempo de jogo some quando a janela perde o foco durante a partida e volta
  certo com ela. Antes parava em um número errado.
- A linha “1 aplicado · 2 por jogo” saiu: ninguém entendia. O relatório completo
  continua no botão ao lado.
- As recomendações explicam o que fazer com um comando: copiar, colar em um
  terminal e pressionar Enter.

## Acessibilidade

| Verificação | Resultado |
|---|---|
| Nomes na árvore AT-SPI, seis áreas e quatro abas | Nenhum botão, chave, campo ou texto do aplicativo sem nome. Restam contêineres internos da libadwaita (linha expansível e itens de lista suspensa), que contêm um item com nome |
| Campos numéricos | Legíveis e editáveis pelo leitor de tela. O do libadwaita 1.10 não aparecia |
| Teclado | Tab alcança o botão do Turbo, os objetivos e as ações; Enter ativa |
| Contraste dos estados neutros | De 4,1:1 para no mínimo 6,2:1 nos temas Padrão e Gamer, claro e escuro |
| Alto contraste | O tema Padrão é usado mesmo com o Gamer escolhido; bordas visíveis |
| Texto em 150 %, sem animações | Sem texto cortado; mesma leitura |
| 1280×720, 1366×768, 2560×1080, escala 1,25 | Sem corte na tela inicial |

Observado em uma sessão Wayland oculta dentro da máquina virtual. **Não
testado:** a fala do Orca, um monitor físico, o Plasma e o Big WindowMaker
reais.

## Teste com leitura de fora

Um agente automático, sem acesso ao código, viu só as capturas, no papel de quem
joga e não tem conhecimento técnico. É uma simulação: não substitui pessoas.

- **Caminho normal:** ativou, abriu o jogo e entendeu que estava otimizado.
- **falcond bloqueado:** não sabia o que fazer com o comando. O texto foi
  corrigido depois disso.
- **Ainda confunde:** a diferença entre “Desativar Turbo” e “Voltar ao normal”,
  e a quantidade de termos técnicos em Otimização.

## Idiomas

29 catálogos, 2.206 mensagens em cada um, nenhuma pendente nem aproximada. O
nome dos tradutores fica em branco de propósito. Os textos novos tiveram uma
revisão automática separada de quem os escreveu. O islandês merece a leitura de
uma pessoa nativa.
