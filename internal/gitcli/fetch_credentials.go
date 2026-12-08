package gitcli

import (
	"context"
	"errors"
	"strings"

	"github.com/devjvao/bearforge/internal/domain"
)

func (c *Client) planFetchRemotes(ctx context.Context, path string, names []string) ([]fetchRemote, error) {
	remotes := make([]fetchRemote, len(names))
	for i, name := range names {
		remotes[i] = fetchRemote{name: name, git: c}
	}
	if c.connection == nil || len(names) == 0 {
		return remotes, nil
	}
	urls, err := c.RemoteURLs(ctx, path, names)
	if err != nil {
		return nil, err
	}
	native := *c
	native.connection = nil
	for i, name := range names {
		remotes[i].git = &native
		if urls[name] != c.connection.url {
			continue
		}
		// Git URL-scoped helper keys also match descendant paths. Only supply
		// the grant when both the configured and rewritten fetch URL match.
		actual, err := c.Run(ctx, path, "remote", "get-url", "--", name)
		if err != nil {
			return nil, err
		}
		if strings.TrimRight(string(actual), "\r\n") == c.connection.url {
			remotes[i].git = c
		}
	}
	return remotes, nil
}

func (c *Client) fetchPlannedRemotes(ctx context.Context, path string, remotes []fetchRemote) error {
	git := c
	if len(remotes) > 0 {
		git = remotes[0].git
		for _, remote := range remotes[1:] {
			if remote.git != git {
				return c.fetchRemotesSeparately(ctx, path, remotes)
			}
		}
	}
	_, err := git.Run(ctx, path, "-c", "fetch.parallel=1", "fetch", "--all", "--prune")
	return err
}

func (c *Client) fetchRemotesSeparately(ctx context.Context, path string, remotes []fetchRemote) error {
	// Git processes fetch-all in configuration order; `git remote` lists
	// names alphabetically. Preserve that order for tags and FETCH_HEAD.
	keys, err := c.Run(ctx, path, "config", "--null", "--name-only", "--get-regexp", `^remote\.[a-zA-Z0-9_-]+\.`)
	if err != nil {
		return err
	}
	pending := make(map[string]fetchRemote, len(remotes))
	for _, remote := range remotes {
		pending[remote.name] = remote
	}
	var ordered []fetchRemote
	for key := range strings.SplitSeq(string(keys), "\x00") {
		name, _, _ := strings.Cut(strings.TrimPrefix(key, "remote."), ".")
		if remote, ok := pending[name]; ok {
			ordered = append(ordered, remote)
			delete(pending, name)
		}
	}
	if len(pending) != 0 {
		return domain.E("conflict", "remote configuration changed before fetch; review the remotes and retry")
	}
	var failures []error
	for i, remote := range ordered {
		if err := ctx.Err(); err != nil {
			return err
		}
		// Keep fetch-all's FETCH_HEAD entries and continue independent remotes
		// after a failure. The combined ref plan was checked before this loop.
		args := []string{"-c", "fetch.parallel=1", "fetch", "--prune"}
		if i != 0 {
			args = append(args, "--append")
		}
		if _, err := remote.git.Run(ctx, path, append(args, "--", remote.name)...); err != nil {
			failures = append(failures, err)
		}
	}
	return errors.Join(failures...)
}
