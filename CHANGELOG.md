# 0.1.4
## Changes
1. `state::App::with_ctrl_c(true)` now also handles `SIGTERM` on Unix in addition to Ctrl-C: the first signal stops gracefully and a second one forces an immediate stop.

# 0.1.3
## New
1. `state::App::with_ctrl_c(true)` enables Ctrl-C handling in `Server::start`: the first Ctrl-C stops gracefully and a second one forces an immediate stop.

# 0.1.2
## Changes
1. The default console logger no longer filters event or span fields; all fields are rendered.

# 0.1.1
## Changes
1. `ResponseError`, invalid response headers inserted by `builder` callbacks, and invalid `Response::file` names now return the error message as a plain-text 500 body instead of an empty 500.

# 0.1.0
First version.
