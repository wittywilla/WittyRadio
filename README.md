# WittyRadio

A WittyMediaServer module for podcasts and internet radio.

- Follow shows by name, by address, or from another app's OPML file. Episodes stream, or download into the library's folder, by themselves if you like.
- Add stations from the free community directory, by address, or from a playlist. Browse them by genre, country and language.
- Continue listening, favourites and recently played are each person's own, and profile limits apply everywhere.
- Every page is drawn by the apps themselves (`screens.json`), the same on each. The module uses only the Host API.

Built in Rust on Module API 7 with the Witty SDK. Work happens on `testing`, moves to `nightly`, then `alpha`.

<!-- witty -->
## Releases

A `v<version>` tag that matches `witty.json` builds the packages, signs them and publishes a release
(`.github/workflows/release.yml`). The *withdraw* workflow on the *Actions* tab takes a version back.
<!-- /witty -->
