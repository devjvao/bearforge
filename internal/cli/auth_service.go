package cli

import (
	"context"
	"strings"
	"sync"

	"github.com/devjvao/bearforge/internal/app"
	"github.com/devjvao/bearforge/internal/auth"
	"github.com/devjvao/bearforge/internal/domain"
	"github.com/devjvao/bearforge/internal/gitcli"
)

type serviceAuthentication func() (*auth.Manager, error)

func (get serviceAuthentication) Resolve(ctx context.Context, request domain.CredentialRequest) (domain.Credential, error) {
	manager, err := get()
	if err != nil {
		return nil, err
	}
	return manager.Resolve(ctx, request)
}

func (get serviceAuthentication) Connections(ctx context.Context) ([]auth.Connection, error) {
	manager, err := get()
	if err != nil {
		return nil, err
	}
	return manager.Connections(ctx)
}

// configureServiceAuthentication keeps selected credentials local to each
// operation and supplies invocation-scoped clients instead of mutable globals.
func (o *options) configureServiceAuthentication(service *app.Service) serviceAuthentication {
	credentials := serviceAuthentication(sync.OnceValues(o.authentication))
	service.Credentials = credentials
	base := service.Git
	service.GitForConnection = func(request domain.CredentialRequest) (app.Git, error) {
		if request.TokenEnv != "" || request.Connection == "" || !strings.HasPrefix(request.GitURL, "https://") {
			return base, nil
		}
		client, ok := base.(*gitcli.Client)
		if !ok {
			return nil, domain.E("unavailable", "Git adapter cannot route a saved connection")
		}
		return o.connectionGit(client, request.Connection, request.GrantID, request.GitURL)
	}
	service.RemoveLegacyGitHelper = func(ctx context.Context, path string, previous, current domain.CredentialRequest) error {
		client, ok := base.(*gitcli.Client)
		if !ok {
			return domain.E("unavailable", "Git adapter cannot migrate a legacy credential helper")
		}
		oldBinding := gitcli.ConnectionBinding{Connection: previous.Connection, GrantID: previous.GrantID, URL: previous.GitURL}
		newBinding := gitcli.ConnectionBinding{Connection: current.Connection, GrantID: current.GrantID, URL: current.GitURL}
		return client.RemoveLegacyGitHelper(ctx, path, oldBinding, newBinding)
	}
	return credentials
}
