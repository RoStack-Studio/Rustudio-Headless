local p = Instance.new("Part")
p.Name = "AgentTower"; p.Size = Vector3.new(4, 20, 4); p.Position = Vector3.new(-12, 10, -6)
p.Color = Color3.fromRGB(255, 80, 200); p.Anchored = true; p.Material = Enum.Material.Neon
p.Parent = workspace
local c = 0
workspace.ChildAdded:Connect(function() c += 1 end)
print("AGENT: part added, children", #workspace:GetChildren())
local path = game:GetService("PathfindingService"):CreatePath()
print("AGENT: done")
