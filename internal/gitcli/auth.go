package gitcli

import (
	"context"
	"net/url"
	"path/filepath"
	"regexp"
	"strings"
	"unicode"

	"github.com/devjvao/bearforge/internal/domain"
)

// ConnectionBinding contains only nonsecret routing metadata for one Git remote.
type ConnectionBinding struct {
	Connection   string
	GrantID      string
	URL          string
	Executable   string
	RegistryPath string
}

func (binding ConnectionBinding) credentialKey() (string, error) {
	u, err := url.Parse(binding.URL)
	if err != nil || u.Scheme != "https" || u.Host == "" || u.User != nil || u.RawQuery != "" || u.Fragment != "" || strings.Contains(binding.URL, "=") || strings.ContainsFunc(binding.URL, unicode.IsControl) {
		return "", domain.E("invalid", "credential routing requires a validated HTTPS remote")
	}
	if binding.Connection == "" || binding.GrantID == "" || strings.ContainsFunc(binding.Connection+binding.GrantID, unicode.IsControl) {
		return "", domain.E("invalid", "credential routing requires a connection and a grant")
	}
	return "credential." + binding.URL, nil
}

func connectionHelper(binding ConnectionBinding) (string, string, error) {
	key, err := binding.credentialKey()
	if err != nil {
		return "", "", err
	}
	if !filepath.IsAbs(binding.Executable) || strings.ContainsFunc(binding.Executable+binding.RegistryPath, unicode.IsControl) {
		return "", "", domain.E("invalid", "credential routing requires a valid absolute executable path and registry path")
	}
	quote := func(value string) string { return "'" + strings.ReplaceAll(value, "'", "'\\''") + "'" }
	executable := filepath.ToSlash(binding.Executable)
	command := "!f() { if result=$(" + quote(executable) + " auth git-credential --connection " + quote(binding.Connection) + " --grant-id " + quote(binding.GrantID) + " --url " + quote(binding.URL)
	if binding.RegistryPath != "" {
		command += " --registry " + quote(filepath.ToSlash(binding.RegistryPath))
	}
	command += " \"$@\"); then printf '%s\\n\\n' \"$result\"; else printf 'quit=true\\n\\n'; printf '%s\\n' 'Bearforge credential helper failed; reinstall Bearforge at its configured path or review the repository connection.' >&2; fi; }; f"
	return key, command, nil
}

// WithConnection returns an immutable invocation-scoped client. It does not
// persist configuration or read the secure store; Git invokes the helper only
// when it needs a credential for the selected remote URL.
func (c *Client) WithConnection(binding ConnectionBinding) (*Client, error) {
	key, helper, err := connectionHelper(binding)
	if err != nil {
		return nil, err
	}
	configured := *c
	configured.connection = &gitConnectionConfig{url: binding.URL, args: []string{"-c", key + ".helper=", "-c", key + ".helper=" + helper, "-c", key + ".useHttpPath=true"}}
	return &configured, nil
}

// RemoveLegacyGitHelper recognizes only the reviewed previous or current grant.
// Fresh repositories and unambiguous native helper chains need no changes.
func (c *Client) RemoveLegacyGitHelper(ctx context.Context, path string, previous, current ConnectionBinding) error {
	if previous.URL != "" && previous.URL != current.URL {
		return domain.E("conflict", "credential reassociation cannot change the remote URL")
	}
	key, err := current.credentialKey()
	if err != nil {
		return err
	}
	reader := *c
	reader.commandConfig = nil
	reader.connection = nil
	helpers, err := reader.localConfigValues(ctx, path, key+".helper")
	if err != nil {
		return err
	}
	// Older releases wrote the reset before appending their helper. A lone
	// reset is indistinguishable from a user's choice to disable inheritance.
	if len(helpers) == 1 && helpers[0] == "" {
		return domain.E("conflict", "this HTTPS origin's single empty local credential.helper disables inherited credentials. Remove the empty value to use inherited helpers. To retain the reset, append the intended native helper or a second empty value. Review the origin's useHttpPath setting and retry")
	}
	for _, helper := range helpers {
		if !strings.Contains(helper, " auth git-credential --connection ") && !strings.Contains(helper, "Bearforge credential helper failed;") {
			continue
		}
		if len(helpers) != 2 || helpers[0] != "" || helpers[1] != helper ||
			(!matchesLegacyHelper(helper, previous) && !matchesLegacyHelper(helper, current)) {
			return domain.E("conflict", "the scoped Bearforge credential helper differs from the reviewed binding; review the local helper configuration")
		}

		// Remove the old path flag first so a failed or interrupted cleanup can
		// still identify the helper and its reset. Leave user-changed values alone.
		pathValues, err := reader.localConfigValues(ctx, path, key+".useHttpPath")
		if err != nil {
			return err
		}
		if len(pathValues) == 1 && pathValues[0] == "true" {
			if _, err := reader.Run(ctx, path, "config", "--local", "--fixed-value", "--unset-all", key+".useHttpPath", "true"); err != nil {
				return err
			}
		}
		// One Git config lock/replacement removes both owned values. A distinct
		// helper added in the meantime does not match this anchored expression.
		pattern := "^(" + regexp.QuoteMeta(helper) + ")?$"
		_, err = reader.Run(ctx, path, "config", "--local", "--unset-all", key+".helper", pattern)
		return err
	}
	return nil
}

func (c *Client) localConfigValues(ctx context.Context, path, key string) ([]string, error) {
	out, err := c.Run(ctx, path, "config", "--local", "--null", "--get-all", key)
	if isExit(err, 1) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return strings.Split(strings.TrimSuffix(string(out), "\x00"), "\x00"), nil
}

// The executable may have moved. Decode its single quoted path and reproduce
// the entire legacy command before claiming ownership. Never execute its text.
var legacyHelperExecutable = regexp.MustCompile("^!f\\(\\) \\{ if result=\\$\\('(([^']|'\\\\'')*)' auth git-credential --connection ")

func matchesLegacyHelper(helper string, binding ConnectionBinding) bool {
	match := legacyHelperExecutable.FindStringSubmatch(helper)
	if match == nil {
		return false
	}
	binding.Executable = filepath.FromSlash(strings.ReplaceAll(match[1], "'\\''", "'"))
	_, expected, err := connectionHelper(binding)
	return err == nil && expected == helper
}
