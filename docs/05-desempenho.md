# Desempenho

> [!IMPORTANT]
> **O efeito desta versão nos quadros por segundo não foi medido.** O computador
> de desenvolvimento não tem o falcond, e a máquina virtual não tem GPU. Os
> números deste documento são do próprio aplicativo. Os resultados antigos de
> [BENCHMARKS.md](BENCHMARKS.md) não valem como evidência desta versão.

## Resultado por classe

| Medição | Classe |
|---|---|
| Tempo para ativar o Turbo | Melhora |
| Despertares do aplicativo em repouso | Melhora |
| Tempo para mostrar uma mudança feita por fora | Melhora |
| Memória, tempo de abertura, CPU | Sem diferença demonstrada |
| FPS médio, 1% low, p95, p99 em jogos | Não medido |
| Consumo, temperatura, ruído, latência de entrada | Não medido |

## Custo do aplicativo

Original (`abdfac08`) contra esta versão, na mesma máquina virtual: 4 núcleos,
renderização por software, janelas de 30 s, duas rodadas alternadas.

| Situação | Medida | Original | Nova |
|---|---|---:|---:|
| Janela aberta, sem jogo | Despertares por segundo | 4,3 / 4,2 | 1,3 / 1,3 |
| Fechado na bandeja | Despertares por segundo | 3,6 / 3,6 | 0,8 / 0,8 |
| Atrás de um jogo | Despertares por segundo | 3,2 / 3,2 | 1,5 / 0,7 |
| Janela aberta | Memória (PSS), MiB | 90 / 91 | 91 / 95 |
| Fechado na bandeja | Memória (PSS), MiB | 49 / 50 | 49 / 51 |
| Atrás de um jogo | Memória (PSS), MiB | 90 / 94 | 91 / 91 |
| Abrir a janela | Milissegundos | 221 / 239 | 225 / 206 |
| Todas | CPU | até 0,07 % | até 0,03 % |
| Todas | Escrita em disco | 0 | 0 |

Duas rodadas mostram uma diferença grande e repetida, como a dos despertares.
Não bastam para afirmar algo sobre memória ou abertura.

O que reduziu os despertares: o estado do falcond passou a vir por sinais do
systemd, com uma releitura por minuto no lugar de uma a cada 10 s. Sair da
Telemetria encerra as leituras que só ela usa.

## Turbo

| Medida | Original | Nova |
|---|---:|---:|
| Ativar | 2,35 a 2,41 s | cerca de 0,4 s |
| Mostrar `systemctl stop falcond` na janela | até 10 s | cerca de 0,3 s |

A mediana de 100 ou mais ciclos está em
[06-testes-e-regressoes.md](06-testes-e-regressoes.md).

## Medir em um jogo

**Medir neste jogo**, no menu do jogo, faz a comparação guiada: Turbo desligado
e ligado, em ordem alternada, com aquecimento descartado e o perfil confirmado
pelo falcond. A conclusão é melhora, regressão ou inconclusivo, e a pessoa
escolhe se mantém o Turbo. O fluxo foi executado na máquina virtual com um
programa simples, em 8 execuções; isso valida o fluxo, não um ganho.

## Protocolo pendente em hardware real

Precisa de autorização para instalar o falcond e ativar o Turbo na máquina
usada.

| Condição | O que é |
|---|---|
| A | Sistema sem intervenção do aplicativo, falcond parado |
| B | Commit original `abdfac08` com o Turbo |
| C | Esta versão com o Turbo |

1. Fixar cena, resolução, preset gráfico, versão do jogo, Proton, driver, kernel
   e alimentação. Registrar tudo.
2. Um jogo nativo com benchmark, um Proton/DXVK e um D3D12/VKD3D-Proton.
3. Descartar a primeira passagem. Pelo menos cinco execuções por condição, na
   ordem ABC, BCA, CAB, repetindo.
4. Registrar 1% low, p95 e p99 do tempo de quadro em ms, FPS médio e travadas
   por minuto. 1% low é o FPS correspondente à média do 1 % de quadros mais
   lentos. Travada é o quadro que passa do dobro da mediana da execução.
5. Comparar por execução, nunca por quadro. C contra B mede a mudança do
   produto; C contra A, o efeito total. Diferença menor que a dispersão é
   inconclusiva.

As ferramentas são as de [BENCHMARKS.md](BENCHMARKS.md), por `cargo xtask bench`.

Expectativa honesta: onde o perfil salvo não era lido, esta versão passa a
aplicar o que o original só dizia aplicar. Quanto isso rende depende do jogo e
da máquina, e só essa medição responde.
