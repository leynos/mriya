//! Server reads, paginated listings, and identity-checked absence checks.

use std::collections::HashMap;

use tokio::time::Instant;

use super::{
    api::{
        LIST_PAGE_SIZE,
        ListQuery,
        Operation,
        checked_json,
        checked_response,
        collect_pages_until,
        request_error,
    },
    models::{Presence, ServerList, ServerModel, ServerResponse, VolumeModel},
};
use crate::{
    ownership::ResourceRef,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

impl ScalewayBackend {
    /// Reads one server through the substitutable HTTP boundary.
    ///
    /// For example, a `{"server": {...}}` response yields that server, while a
    /// provider denial becomes an `AccessDenied` error.
    pub(in crate::scaleway) async fn get_server(
        &self,
        resource: &ResourceRef,
    ) -> Result<ServerModel, ScalewayBackendError> {
        let response = self
            .server_call(reqwest::Method::GET, resource, Operation("get server"))
            .await?;
        let parsed: ServerResponse = response
            .json()
            .await
            .map_err(|error| request_error(Operation("get server"), &error))?;
        Ok(parsed.server)
    }

    /// Reads one server for teardown, returning its explicit attachment map.
    ///
    /// Teardown acts on the server's volume map, so this read is stricter than
    /// [`Self::get_server`]: the identity must match the recorded server and
    /// the provider must report the attachment map. An omitted map would
    /// otherwise decode as "nothing attached" and let the caller delete a
    /// server that still holds a preserved volume.
    ///
    /// # Errors
    ///
    /// Returns the read failure, an identity mismatch, or a provider error when
    /// the response omitted the attachment map.
    pub(in crate::scaleway) async fn get_server_for_teardown(
        &self,
        resource: &ResourceRef,
        project: &str,
    ) -> Result<(ServerModel, HashMap<String, VolumeModel>), ScalewayBackendError> {
        let server = self.get_server(resource).await?;
        verify_server_identity(
            &server,
            ExpectedServer {
                operation: Operation("get server"),
                id: resource.id(),
                zone: resource.zone(),
                project,
            },
        )?;
        let attachments = server.attached_volumes()?.clone();
        Ok((server, attachments))
    }

    /// Sends one authenticated request to a server endpoint.
    async fn server_call(
        &self,
        method: reqwest::Method,
        resource: &ResourceRef,
        operation: Operation,
    ) -> Result<reqwest::Response, ScalewayBackendError> {
        checked_response(operation, self.server_endpoint(method, resource)).await
    }

    /// Builds an authenticated request against one server's endpoint.
    fn server_endpoint(
        &self,
        method: reqwest::Method,
        resource: &ResourceRef,
    ) -> reqwest::RequestBuilder {
        let url = self.instance_zone_url(resource.zone(), &format!("servers/{}", resource.id()));
        self.authorized(self.http_client.request(method, &url))
    }

    /// Lists servers in `zone`, optionally keeping only those tagged `tag`.
    ///
    /// The collected pages are filtered locally: a server must agree with the
    /// requested zone and project when it reports them, and must carry `tag`
    /// exactly. Filtering locally is what makes a provider-side tag or zone
    /// filter advisory rather than trusted, and filtering after pagination
    /// keeps a filtered-out page from ending the listing early.
    ///
    /// # Errors
    ///
    /// Returns the first page failure, or a provider error when pagination does
    /// not terminate.
    pub(in crate::scaleway) async fn list_servers(
        &self,
        query: ListQuery<'_>,
    ) -> Result<Vec<ServerModel>, ScalewayBackendError> {
        let page_items = self
            .list_server_pages(query, None)
            .await?
            .unwrap_or_default();
        Ok(filter_servers(page_items, query))
    }

    /// Lists servers within `deadline`, returning `None` when it expires.
    ///
    /// The deadline is enforced through pagination, so a page that becomes
    /// ready at or after expiry cannot be accepted and cannot start another
    /// page or another caller's poll.
    pub(in crate::scaleway) async fn list_servers_before(
        &self,
        query: ListQuery<'_>,
        deadline: Instant,
    ) -> Result<Option<Vec<ServerModel>>, ScalewayBackendError> {
        Ok(self
            .list_server_pages(query, Some(deadline))
            .await?
            .map(|page_items| filter_servers(page_items, query)))
    }

    /// Fetches every server page, optionally bounded by `deadline`.
    ///
    /// Without a deadline the listing cannot be cut short, so it yields `Some`
    /// unless a page fetch fails.
    async fn list_server_pages(
        &self,
        query: ListQuery<'_>,
        deadline: Option<Instant>,
    ) -> Result<Option<Vec<ServerModel>>, ScalewayBackendError> {
        collect_pages_until(Operation("list servers"), deadline, |page| {
            self.fetch_server_page(query, page)
        })
        .await
    }

    /// Fetches one page of [`ScalewayBackend::list_servers`].
    async fn fetch_server_page(
        &self,
        query: ListQuery<'_>,
        page: u32,
    ) -> Result<Vec<ServerModel>, ScalewayBackendError> {
        let url = self.instance_zone_url(query.zone, "servers");
        let page_text = page.to_string();
        let mut request = self.authorized(self.http_client.get(&url)).query(&[
            ("project", query.project_id),
            ("per_page", &LIST_PAGE_SIZE.to_string()),
            ("page", &page_text),
        ]);
        if let Some(filter) = query.tag {
            request = request.query(&[("tags", filter)]);
        }

        let response: ServerList = checked_json(Operation("list servers"), request).await?;
        Ok(response.servers)
    }

    /// Checks whether a recorded server still exists.
    ///
    /// A 404 is only evidence: absence is confirmed by a successful,
    /// identity-checked listing in the recorded zone and project. A denial or
    /// any other failure is returned as an error, because cleanup cannot
    /// report a resource gone without proof.
    ///
    /// # Errors
    ///
    /// Returns the provider failure that prevented the check, including an
    /// identity mismatch between the recorded and returned resource.
    pub(in crate::scaleway) async fn server_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<ServerModel>, ScalewayBackendError> {
        let zone = resource.zone();
        match self.get_server(resource).await {
            Ok(server) => {
                verify_server_identity(
                    &server,
                    ExpectedServer {
                        operation: Operation("get server"),
                        id: resource.id(),
                        zone,
                        project: project_id,
                    },
                )?;
                Ok(Presence::Present(server))
            }
            Err(ScalewayBackendError::NotFound { .. }) => {
                // The unfiltered listing is deliberate: a row whose ID matches
                // but whose scope contradicts the record must be an error, and
                // the filtered listing would have dropped it before the check.
                let servers = self
                    .list_servers_unfiltered(ListQuery {
                        zone,
                        project_id,
                        tag: None,
                    })
                    .await?;
                let Some(server) = servers
                    .into_iter()
                    .find(|server| server.id == resource.id())
                else {
                    return Ok(Presence::ConfirmedAbsent);
                };
                verify_server_identity(
                    &server,
                    ExpectedServer {
                        operation: Operation("list servers"),
                        id: resource.id(),
                        zone,
                        project: project_id,
                    },
                )?;
                Ok(Presence::Present(server))
            }
            Err(error) => Err(error),
        }
    }

    /// Lists servers in `zone` without applying the local scope or tag filters.
    ///
    /// The presence check uses this so a row that contradicts the recorded
    /// scope is still visible to the identity check.
    async fn list_servers_unfiltered(
        &self,
        query: ListQuery<'_>,
    ) -> Result<Vec<ServerModel>, ScalewayBackendError> {
        Ok(self
            .list_server_pages(query, None)
            .await?
            .unwrap_or_default())
    }

    /// Deletes a server and leaves verification to the caller.
    ///
    /// # Errors
    ///
    /// Returns a classified provider error; a 404 means the server is already
    /// gone, which the caller must still verify by listing.
    pub(in crate::scaleway) async fn delete_server(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError> {
        self.server_call(
            reqwest::Method::DELETE,
            resource,
            Operation("delete server"),
        )
        .await?;
        Ok(())
    }
}

/// Applies the local zone, project, and tag filters to a server listing.
fn filter_servers(page_items: Vec<ServerModel>, query: ListQuery<'_>) -> Vec<ServerModel> {
    page_items
        .into_iter()
        .filter(|server| server.is_in_zone(query.zone))
        .filter(|server| server.is_in_project(query.project_id))
        .filter(|server| query.tag.is_none_or(|wanted| server.has_tag(wanted)))
        .collect()
}

/// Identity of a fetched resource, checked against the request that named it.
#[derive(Clone, Copy, Debug)]
pub(in crate::scaleway) struct FetchedIdentity<'a> {
    /// Operation that returned the resource.
    pub(in crate::scaleway) operation: Operation,
    /// Identifier the provider returned.
    pub(in crate::scaleway) id: &'a str,
    /// Zone the provider reported, possibly empty.
    pub(in crate::scaleway) zone: &'a str,
    /// Project the provider reported, possibly empty.
    pub(in crate::scaleway) project: &'a str,
}

/// The server a read was asked for, as recorded by the run.
#[derive(Clone, Copy, Debug)]
pub(in crate::scaleway) struct ExpectedServer<'a> {
    /// Operation that returned the server.
    pub(in crate::scaleway) operation: Operation,
    /// Identifier the run recorded.
    pub(in crate::scaleway) id: &'a str,
    /// Zone the run recorded.
    pub(in crate::scaleway) zone: &'a str,
    /// Project the run recorded.
    pub(in crate::scaleway) project: &'a str,
}

/// Rejects a fetched server whose identifier or scope contradicts the record.
///
/// The identifier check matters because a zone- and project-scoped read that
/// returns a different server would otherwise let cleanup power off, detach
/// from, and delete a server the run never created.
pub(in crate::scaleway) fn verify_server_identity(
    server: &ServerModel,
    expected: ExpectedServer<'_>,
) -> Result<(), ScalewayBackendError> {
    if server.id != expected.id {
        return Err(ScalewayBackendError::Provider {
            message: format!(
                "{operation} returned {actual}, but {expected_id} was requested",
                operation = expected.operation,
                actual = server.id,
                expected_id = expected.id
            ),
        });
    }
    ensure_identity(
        FetchedIdentity {
            operation: expected.operation,
            id: &server.id,
            zone: &server.zone,
            project: &server.project,
        },
        ExpectedScope {
            zone: expected.zone,
            project: expected.project,
        },
    )
}

/// The zone and project a fetched resource must agree with.
#[derive(Clone, Copy, Debug)]
pub(in crate::scaleway) struct ExpectedScope<'a> {
    /// Zone the record names.
    pub(in crate::scaleway) zone: &'a str,
    /// Project the record names.
    pub(in crate::scaleway) project: &'a str,
}

/// Rejects a fetched resource whose zone or project contradicts the request.
///
/// An omitted field is accepted: the request URL and query already scope the
/// call, and some provider responses omit these fields. A *contradicting* field
/// is a hard error, because deleting a same-identifier resource from another
/// project would be catastrophic.
pub(in crate::scaleway) fn ensure_identity(
    actual: FetchedIdentity<'_>,
    expected: ExpectedScope<'_>,
) -> Result<(), ScalewayBackendError> {
    let FetchedIdentity {
        operation,
        id,
        zone: actual_zone,
        project: actual_project,
    } = actual;
    if !actual_zone.trim().is_empty() && actual_zone != expected.zone {
        return Err(ScalewayBackendError::Provider {
            message: format!(
                "{operation} returned {id} in zone {actual_zone}, but {expected_zone} was requested",
                expected_zone = expected.zone
            ),
        });
    }
    if !actual_project.trim().is_empty() && actual_project != expected.project {
        return Err(ScalewayBackendError::Provider {
            message: format!(
                "{operation} returned {id} in project {actual_project}, but {expected_project} was requested",
                expected_project = expected.project
            ),
        });
    }
    Ok(())
}
