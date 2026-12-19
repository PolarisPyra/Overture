# Overture

## After making changes

Always build and install the latest version once you've finished changing the code:

```sh
./scripts/install.sh
```

This does a release build of `overture-desktop` and installs it to `~/.local/bin/overture`, along with the desktop entry and icons. The build takes about 3–4 minutes, so give the command a long timeout. If the build fails, fix the error and run it again. Don't report the work as done until the install succeeds. Then tell the user to restart Overture.
