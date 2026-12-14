# App Server 进程组合

由 `serve` 以产品配置（`--product-home`）真实装配生成，只含进程层，不含 Agent 实例。重新生成：`cargo run -p xtask -- graph`。

```mermaid
%% Generated from live rutis diagnostics; do not edit.
flowchart LR
  subgraph process["process"]
    p1["root"]
    p2["rutis-loader"]
    p81["Attachments"]
    p80["goal"]
    p79["Questions"]
    p78["PromptSuggestion"]
    p77["PrepareModelHost"]
    p76["ContextCompaction"]
    p75["CommandRules"]
    p74["PromptSources"]
    p73["ShellInput"]
    p72["Recall"]
    p71["Wait"]
    p70["WorkspaceTools"]
    p69["BranchTool"]
    p68["ToolExecution"]
    p67["Permission"]
    p66["ModelProvider"]
    p65["Loop"]
    p64["Prompt"]
    p63["ContextPreparation"]
    p62["ToolRegistry"]
    p61["InputQueue"]
    p60["SessionMethods"]
    p59["TimelineTree"]
    p58["SessionBroadcast"]
    p57["session-title"]
    p56["PartRegistry"]
    p55["Transport"]
    p54["Rpc"]
    p53["ShowPane"]
    p52["Connection"]
    p51["UiHost"]
    p50["SessionHistory"]
    p49["Collaboration"]
    p48["Agents"]
    p47["CollaborationDirectory"]
    p46["AgentDirectory"]
    p45["PluginManager"]
    p44["memory"]
    p43["Environments"]
    p42["CollaborationModelPolicy"]
    p41["HooksSettings"]
    p40["PermissionRules"]
    p39["SkillsCatalog"]
    p38["ExecutionBackend"]
    p37["StorageUsage"]
    p36["Scratch"]
    p35["GitWorkspace"]
    p34["output-style"]
    p33["reply-language"]
    p32["widgets"]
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
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p81
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p80
  p16 -->|"lacus_app_server::settings::SettingsService"| p80
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p79
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p78
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p77
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p76
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p75
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p74
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p73
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p72
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p71
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p70
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p69
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p68
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p67
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p66
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p65
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p64
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p63
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p62
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p61
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p60
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p59
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p58
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p57
  p16 -->|"lacus_app_server::settings::SettingsService"| p57
  p52 -->|"lacus_app_server::connection::ConnectionHub"| p55
  p3 -->|"lacus_app_server::control::ServerControl"| p55
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p55
  p48 -->|"lacus_app_server::agents::AgentIndex"| p54
  p49 -->|"lacus_app_server::collaboration::Collaboration"| p54
  p52 -->|"lacus_app_server::connection::ConnectionHub"| p54
  p3 -->|"lacus_app_server::control::ServerControl"| p54
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p54
  p2 -->|"rutis_loader::loader::Loader"| p54
  p52 -->|"lacus_agent_capabilities::environment_clients::SessionClientsHost"| p53
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p53
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p53
  p31 -->|"lacus_app_server::terminals::TerminalNames"| p53
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p52
  p3 -->|"lacus_app_server::control::ServerControl"| p52
  p51 -->|"lacus_app_server::ui_host::UiHost"| p52
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p50
  p48 -->|"lacus_app_server::agents::AgentIndex"| p50
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p49
  p48 -->|"lacus_app_server::agents::AgentIndex"| p49
  p47 -->|"lacus_app_server::collaboration::CollaborationDirectory"| p49
  p16 -->|"lacus_app_server::settings::SettingsService"| p49
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p48
  p46 -->|"lacus_app_server::agents::AgentDirectory"| p48
  p16 -->|"lacus_app_server::settings::SettingsService"| p48
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p48
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p48
  p2 -->|"rutis_loader::loader::Loader"| p48
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p45
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p45
  p2 -->|"rutis_loader::loader::Loader"| p45
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p44
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p44
  p16 -->|"lacus_app_server::settings::SettingsService"| p44
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p43
  p16 -->|"lacus_app_server::settings::SettingsService"| p43
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p42
  p16 -->|"lacus_app_server::settings::SettingsService"| p42
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p41
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p41
  p16 -->|"lacus_app_server::settings::SettingsService"| p41
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p40
  p16 -->|"lacus_app_server::settings::SettingsService"| p40
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p39
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p39
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p39
  p16 -->|"lacus_app_server::settings::SettingsService"| p39
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p38
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p38
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p37
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p36
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p35
  p16 -->|"lacus_app_server::settings::SettingsService"| p35
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p34
  p16 -->|"lacus_app_server::settings::SettingsService"| p34
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p33
  p16 -->|"lacus_app_server::settings::SettingsService"| p33
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p32
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p31
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p31
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p31
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p30
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p30
  p27 -->|"lacus_agent_capabilities::execution_settings::ExecutionSettingsHost"| p29
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p29
  p16 -->|"lacus_app_server::settings::SettingsService"| p28
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p27
  p16 -->|"lacus_app_server::settings::SettingsService"| p27
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p26
  p16 -->|"lacus_app_server::settings::SettingsService"| p26
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p25
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p25
  p24 -->|"lacus_app_server::mcp::publication::Publication"| p25
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p25
  p16 -->|"lacus_app_server::settings::SettingsService"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p23
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p22
  p16 -->|"lacus_app_server::settings::SettingsService"| p22
  p46 -->|"dyn rutis_bridge::session::services::HostDispatch#sessions"| p21
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p21
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p21
  p16 -->|"lacus_app_server::settings::SettingsService"| p21
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p20
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p20
  p16 -->|"lacus_app_server::settings::SettingsService"| p20
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p19
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p19
  p56 -->|"lacus_agent_runtime::parts::PartRegistry"| p18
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
  p48 -->|"lacus_app_server::agents::AgentIndex"| p14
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
