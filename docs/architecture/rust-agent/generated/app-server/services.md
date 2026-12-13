# App Server 进程组合

由 `serve` 以产品配置（`--product-home`）真实装配生成，只含进程层，不含 Agent 实例。重新生成：`cargo run -p xtask -- graph`。

```mermaid
%% Generated from live rutis diagnostics; do not edit.
flowchart LR
  subgraph process["process"]
    p1["root"]
    p2["rutis-loader"]
    p75["Attachments"]
    p74["goal"]
    p73["Questions"]
    p72["PromptSuggestion"]
    p71["PrepareModelHost"]
    p70["ContextCompaction"]
    p69["CommandRules"]
    p68["PromptSources"]
    p67["ShellInput"]
    p66["Recall"]
    p65["Wait"]
    p64["WorkspaceTools"]
    p63["BranchTool"]
    p62["ToolExecution"]
    p61["Permission"]
    p60["ModelProvider"]
    p59["Loop"]
    p58["Prompt"]
    p57["ContextPreparation"]
    p56["ToolRegistry"]
    p55["InputQueue"]
    p54["SessionMethods"]
    p53["TimelineTree"]
    p52["SessionBroadcast"]
    p51["session-title"]
    p50["PartRegistry"]
    p49["Transport"]
    p48["Rpc"]
    p47["Connection"]
    p46["UiHost"]
    p45["Collaboration"]
    p44["Agents"]
    p43["CollaborationDirectory"]
    p42["AgentDirectory"]
    p41["PluginManager"]
    p40["memory"]
    p39["Environments"]
    p38["CollaborationModelPolicy"]
    p37["HooksSettings"]
    p36["PermissionRules"]
    p35["SkillsCatalog"]
    p34["ExecutionBackend"]
    p33["Scratch"]
    p32["GitWorkspace"]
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
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p75
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p74
  p16 -->|"lacus_app_server::settings::SettingsService"| p74
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p73
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p72
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p71
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p70
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p69
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p68
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p67
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p66
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p65
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p64
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p63
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p62
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p61
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p60
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p59
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p58
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p57
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p56
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p55
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p54
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p53
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p52
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p51
  p16 -->|"lacus_app_server::settings::SettingsService"| p51
  p47 -->|"lacus_app_server::connection::ConnectionHub"| p49
  p3 -->|"lacus_app_server::control::ServerControl"| p49
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p49
  p44 -->|"lacus_app_server::agents::AgentIndex"| p48
  p45 -->|"lacus_app_server::collaboration::Collaboration"| p48
  p47 -->|"lacus_app_server::connection::ConnectionHub"| p48
  p3 -->|"lacus_app_server::control::ServerControl"| p48
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p48
  p2 -->|"rutis_loader::loader::Loader"| p48
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p47
  p3 -->|"lacus_app_server::control::ServerControl"| p47
  p46 -->|"lacus_app_server::ui_host::UiHost"| p47
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p45
  p44 -->|"lacus_app_server::agents::AgentIndex"| p45
  p43 -->|"lacus_app_server::collaboration::CollaborationDirectory"| p45
  p16 -->|"lacus_app_server::settings::SettingsService"| p45
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p44
  p42 -->|"lacus_app_server::agents::AgentDirectory"| p44
  p16 -->|"lacus_app_server::settings::SettingsService"| p44
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p44
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p44
  p2 -->|"rutis_loader::loader::Loader"| p44
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p41
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p41
  p2 -->|"rutis_loader::loader::Loader"| p41
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p40
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p40
  p16 -->|"lacus_app_server::settings::SettingsService"| p40
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p39
  p16 -->|"lacus_app_server::settings::SettingsService"| p39
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p38
  p16 -->|"lacus_app_server::settings::SettingsService"| p38
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p37
  p16 -->|"lacus_app_server::settings::SettingsService"| p37
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p36
  p16 -->|"lacus_app_server::settings::SettingsService"| p36
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p35
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p35
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p35
  p16 -->|"lacus_app_server::settings::SettingsService"| p35
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p34
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p34
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p33
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p32
  p16 -->|"lacus_app_server::settings::SettingsService"| p32
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p31
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p31
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p31
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p30
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p30
  p27 -->|"lacus_agent_capabilities::execution_settings::ExecutionSettingsHost"| p29
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p29
  p16 -->|"lacus_app_server::settings::SettingsService"| p28
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p27
  p16 -->|"lacus_app_server::settings::SettingsService"| p27
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p26
  p16 -->|"lacus_app_server::settings::SettingsService"| p26
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p25
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p25
  p24 -->|"lacus_app_server::mcp::publication::Publication"| p25
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p25
  p16 -->|"lacus_app_server::settings::SettingsService"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p23
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p22
  p16 -->|"lacus_app_server::settings::SettingsService"| p22
  p42 -->|"dyn rutis_bridge::session::services::HostDispatch#sessions"| p21
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p21
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p21
  p16 -->|"lacus_app_server::settings::SettingsService"| p21
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p20
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p20
  p16 -->|"lacus_app_server::settings::SettingsService"| p20
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p19
  p50 -->|"lacus_agent_runtime::parts::PartRegistry"| p18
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
  p44 -->|"lacus_app_server::agents::AgentIndex"| p14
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
