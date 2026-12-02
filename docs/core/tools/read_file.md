# `read_file`

`read_file` resolves a relative path against the agent's `workdir`, never the core's own directory. It refuses,
with the reason and without reading, an environment file such as `.env`, a credential store under `LINA_HOME`
(and under each of its profiles), and a device file. What it does read has secrets masked before the model sees it.
A private key block is masked on every line it touches, whichever part of it a page holds.
