# Changelog

What changed in WittyRadio, newest first. What changed before it had a repository of its own is in the
[WittyMediaServer changelog](https://github.com/wittywilla/WittyMediaServer/blob/master/CHANGELOG.md).

## 0.10.0-alpha.1

Built with WittyModule 0e5b989.

Ported to module API 7, in Rust, for servers 0.10.0-alpha and newer. A library of shows and a library of stations are libraries of the server that this module holds, with their episodes and stations as items; the server draws their pages and decides who sees what. What the module adds is screens (SDUI 9) for following a show, finding a station in the directory, adding one by address or playlist, and seeing how a station is doing, and relay routes that play a station or an episode through the server.

Everything the 0.9 version did is kept: feeds read every two hours, episodes downloaded without ever replacing a file, feeds and streams reached only on the internet, song titles taken out of a stream, HLS rewritten so it stops growing, and the station directory with its limits. The 0.9 pages for podcast search (which used a directory run by a company) are not carried over. What was kept by the 0.9 version is not carried over.
