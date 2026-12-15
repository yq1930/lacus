# App Server 进程组合

由 `serve` 以产品配置（`--product-home`）真实装配生成，只含进程层，不含 Agent 实例。重新生成：`cargo run -p xtask -- graph`。

```mermaid
%% Generated from live rutis diagnostics; do not edit.
flowchart LR
  subgraph process["process"]
    p1["root"]
    p2["rutis-loader"]
    p82["Attachments"]
    p81["goal"]
    p80["Questions"]
    p79["PromptSuggestion"]
    p78["PrepareModelHost"]
    p77["ContextCompaction"]
    p76["CommandRules"]
    p75["PromptSources"]
    p74["ShellInput"]
    p73["Recall"]
    p72["Wait"]
    p71["WorkspaceTools"]
    p70["BranchTool"]
    p69["ToolExecution"]
    p68["Permission"]
    p67["ModelProvider"]
    p66["Loop"]
    p65["Prompt"]
    p64["ContextPreparation"]
    p63["ToolRegistry"]
    p62["InputQueue"]
    p61["SessionMethods"]
    p60["TimelineTree"]
    p59["SessionBroadcast"]
    p58["session-title"]
    p57["PartRegistry"]
    p56["Transport"]
    p55["Rpc"]
    p54["Connection"]
    p53["UiHost"]
    p52["SessionHistory"]
    p51["Collaboration"]
    p50["Agents"]
    p49["CollaborationDirectory"]
    p48["AgentDirectory"]
    p47["PluginManager"]
    p46["memory"]
    p45["Environments"]
    p44["PluginAgents"]
    p43["CollaborationModelPolicy"]
    p42["HooksSettings"]
    p41["PermissionRules"]
    p40["SkillsCatalog"]
    p39["ExecutionBackend"]
    p38["StorageUsage"]
    p37["Scratch"]
    p36["GitWorkspace"]
    p35["output-style"]
    p34["reply-language"]
    p33["widgets"]
    p32["ShowPane"]
    p31["Terminals"]
    p30["ExecShellSettings"]
    p29["HostPlatform"]
    p28["PromptSuggestionSettings"]
    p27["ExecutionSettings"]
    p26["lsp"]
    p25["Mcp"]
    p24["McpPublication"]
    p23["AuxiliaryModelSettings"]
    p22["ModelLog"]
    p21["notifications"]
    p20["computer"]
    p19["browser"]
    p18["web"]
    p17["SettingsMethods"]
    p16["Settings"]
    p15["Modality"]
    p14["Provider"]
    p13["GrokOAuth"]
    p12["OpenAICodexOAuth"]
    p11["ManagedProviderMethods"]
    p10["PluginFiles"]
    p9["ManagedProviders"]
    p8["ManagementMethods"]
    p7["SessionStore"]
    p6["SqliteStorage"]
    p5["Aimux"]
    p4["FileStorage"]
    p3["ServerControl"]
  end
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p82
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p81
  p16 -->|"lacus_app_server::settings::SettingsService"| p81
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p80
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p79
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p78
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p77
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p76
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p75
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p74
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p73
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p72
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p71
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p70
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p69
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p68
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p67
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p66
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p65
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p64
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p63
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p62
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p61
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p60
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p59
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p58
  p16 -->|"lacus_app_server::settings::SettingsService"| p58
  p54 -->|"lacus_app_server::connection::ConnectionHub"| p56
  p3 -->|"lacus_app_server::control::ServerControl"| p56
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p56
  p50 -->|"lacus_app_server::agents::AgentIndex"| p55
  p51 -->|"lacus_app_server::collaboration::Collaboration"| p55
  p54 -->|"lacus_app_server::connection::ConnectionHub"| p55
  p3 -->|"lacus_app_server::control::ServerControl"| p55
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p55
  p2 -->|"rutis_loader::loader::Loader"| p55
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p54
  p3 -->|"lacus_app_server::control::ServerControl"| p54
  p53 -->|"lacus_app_server::ui_host::UiHost"| p54
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p52
  p50 -->|"lacus_app_server::agents::AgentIndex"| p52
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p51
  p50 -->|"lacus_app_server::agents::AgentIndex"| p51
  p49 -->|"lacus_app_server::collaboration::CollaborationDirectory"| p51
  p16 -->|"lacus_app_server::settings::SettingsService"| p51
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p50
  p48 -->|"lacus_app_server::agents::AgentDirectory"| p50
  p16 -->|"lacus_app_server::settings::SettingsService"| p50
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p50
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p50
  p2 -->|"rutis_loader::loader::Loader"| p50
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p47
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p47
  p2 -->|"rutis_loader::loader::Loader"| p47
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p46
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p46
  p16 -->|"lacus_app_server::settings::SettingsService"| p46
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p45
  p16 -->|"lacus_app_server::settings::SettingsService"| p45
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p44
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p44
  p16 -->|"lacus_app_server::settings::SettingsService"| p44
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p43
  p16 -->|"lacus_app_server::settings::SettingsService"| p43
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p42
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p42
  p16 -->|"lacus_app_server::settings::SettingsService"| p42
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p41
  p16 -->|"lacus_app_server::settings::SettingsService"| p41
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p40
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p40
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p40
  p16 -->|"lacus_app_server::settings::SettingsService"| p40
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p39
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p39
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p38
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p38
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p36
  p16 -->|"lacus_app_server::settings::SettingsService"| p36
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p35
  p16 -->|"lacus_app_server::settings::SettingsService"| p35
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p34
  p16 -->|"lacus_app_server::settings::SettingsService"| p34
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p33
  p54 -->|"lacus_agent_capabilities::environment_clients::SessionClientsHost"| p32
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p32
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p32
  p31 -->|"lacus_app_server::terminals::TerminalNames"| p32
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p31
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p31
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p31
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p30
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p30
  p27 -->|"lacus_agent_capabilities::execution_settings::ExecutionSettingsHost"| p29
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p29
  p16 -->|"lacus_app_server::settings::SettingsService"| p28
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p27
  p16 -->|"lacus_app_server::settings::SettingsService"| p27
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p26
  p16 -->|"lacus_app_server::settings::SettingsService"| p26
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p25
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p25
  p24 -->|"lacus_app_server::mcp::publication::Publication"| p25
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p25
  p16 -->|"lacus_app_server::settings::SettingsService"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p23
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p22
  p16 -->|"lacus_app_server::settings::SettingsService"| p22
  p48 -->|"dyn rutis_bridge::session::services::HostDispatch#sessions"| p21
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p21
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p21
  p16 -->|"lacus_app_server::settings::SettingsService"| p21
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p20
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p20
  p16 -->|"lacus_app_server::settings::SettingsService"| p20
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p19
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p19
  p57 -->|"lacus_agent_runtime::parts::PartRegistry"| p18
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p18
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p18
  p16 -->|"lacus_app_server::settings::SettingsService"| p18
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p17
  p16 -->|"lacus_app_server::settings::SettingsService"| p17
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p16
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p16
  p14 -->|"lacus_agent_capabilities::host::ModelSelectionHost"| p15
  p14 -->|"lacus_agent_capabilities::host::SelectableModelsHost"| p15
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p15
  p16 -->|"lacus_app_server::settings::SettingsService"| p15
  p5 -->|"lacus_agent_capabilities::host::ModelHost"| p14
  p50 -->|"lacus_app_server::agents::AgentIndex"| p14
  p12 -->|"lacus_app_server::codex_oauth::OpenAICodexOAuthService"| p14
  p13 -->|"lacus_app_server::grok_oauth::GrokOAuthService"| p14
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p14
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p14
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p14
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p13
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p13
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p12
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p12
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p11
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p11
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p10
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p7
```
