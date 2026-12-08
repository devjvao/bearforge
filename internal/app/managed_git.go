package app

import (
	"context"
	"strings"

	"github.com/devjvao/bearforge/internal/domain"
)

// migrateGitHelper retires a shared helper left by an older Bearforge version.
// A reviewed reassociation may also authorize removing the previous grant.
func (s *Service) migrateGitHelper(ctx context.Context, path string, previous, current domain.CredentialRequest) error {
	if current.GitURL == "" || current.Connection == "" || current.TokenEnv != "" {
		return nil
	}
	if s.RemoveLegacyGitHelper == nil {
		return domain.E("unavailable", "legacy Git credential helper migration is unavailable")
	}
	return s.RemoveLegacyGitHelper(ctx, path, previous, current)
}

// The registered origin and grant identify the legacy helper even when an API
// token override is active or the original connection is no longer available.
func (s *Service) migrateRegisteredGitHelper(ctx context.Context, path string, repo domain.Repository) error {
	binding := domain.CredentialRequest{GitURL: repo.Remotes["origin"], Connection: repo.Provider["connection"], GrantID: repo.Provider["grant_id"]}
	if !strings.HasPrefix(binding.GitURL, "https://") || binding.Connection == "" || binding.GrantID == "" {
		return nil
	}
	return s.migrateGitHelper(ctx, path, domain.CredentialRequest{}, binding)
}

// managedGit selects the saved HTTPS grant for a network operation. Fetch-all
// passes an empty remote; the Git adapter scopes its helper to the exact origin.
func (s *Service) managedGit(repo domain.Repository, remote string) (Git, error) {
	origin := repo.Remotes["origin"]
	if repo.Provider["token_env"] != "" || !strings.HasPrefix(origin, "https://") || (remote != "" && repo.Remotes[remote] != origin) {
		return s.Git, nil
	}
	conn, grant := repo.Provider["connection"], repo.Provider["grant_id"]
	if (conn == "") != (grant == "") {
		return nil, domain.E("invalid", "repository %s requires both a saved connection and its grant identity", repo.ID)
	}
	if conn == "" {
		return s.Git, nil
	}
	req := importCredentialRequest(repo)
	// A repository attached by repo rebind need not have discovery metadata.
	req.GitURL = origin
	if s.GitForConnection == nil {
		return nil, domain.E("unavailable", "Git cannot route the repository's saved HTTPS connection")
	}
	return s.GitForConnection(req)
}
