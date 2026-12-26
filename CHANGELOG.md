# Changelog

What changed in WittyRadio, newest first. What changed before it had a repository of its own is in the
[WittyMediaServer changelog](https://github.com/wittywilla/WittyMediaServer/blob/master/CHANGELOG.md).

## 0.10.0-alpha.1

Built with WittyModule 0e5b989.

Ported to module API 7, in Rust, for servers 0.10.0-alpha and newer. A library of shows and a library of stations are libraries of the server that this module holds, with their episodes and stations as items; the server draws their pages and decides who sees what. What the module adds is screens (SDUI 9) for following a show, finding a station in the directory, adding one by address or playlist, and seeing how a station is doing, and relay routes that play a station or an episode through the server.

Everything the 0.9 version did is kept: feeds read every two hours, episodes downloaded without ever replacing a file, feeds and streams reached only on the internet, song titles taken out of a stream, HLS rewritten so it stops growing, and the station directory with its limits. What was kept by the 0.9 version is not carried over.

New since the port:

- The pages say each thing once: with nothing added yet there is one way to start for shows and one for stations, and a search that finds nothing says so.
- Shows, episodes and stations have their pictures: covers larger than the server keeps are made smaller, and GIF and icon logos are made into PNG.
- Previous and next go through the stations of the list on the "Radio and podcasts" page too.
- An episode's card starts with its date, and leaves the show's name out where only one show is in the row.
- Empty lists of shows offer an administrator **Find a show**.
- The first show or station goes into the library that is there, an empty one with a name of its own too: no second one is made beside it.
- The menu entry is "Radio and podcasts", so it isn't mistaken for a radio library beside it.
- Podcasts and radio libraries have pages of their own on every app: continue listening, new episodes, favorite and recently played stations, and search with genres, countries and languages.
- Pages for a show, an episode and a station, with play, start again, played or not, favorite, stations like this one, and why a station is off the air.
- Find a show by name, by its feed's address, or bring them from another podcast app as an OPML file; save the list as one.
- Downloaded episodes go into the library's folder. A show can download its newest episodes by itself and remove the older ones, and a download can be removed.
- Add stations by searching the free directory by genre, country and language, 30 at a time, and from a playlist file.
- The server makes sure that only the internet is reached (`network.internet`), and the feeds are first read a minute after the start.
