/* build/lavapipe-check.c: build/lavapipe.sh runs this on the lavapipe it built, before it puts it in place. One
 * compute shader that LLVM 20 compiled wrong (x86sim#905, llvm/llvm-project#152913, fixed in LLVM 21.1): with
 * x = -1, SwiftUI's path fills in one winding direction drew nothing, because saturate(fabs(x)) in half gave 0.
 *   cc -I<Mesa's include> -o lavapipe-check build/lavapipe-check.c -ldl
 *   VK_DRIVER_FILES=<dir>/lvp_icd.json ./lavapipe-check      exit 0: right; 1: wrong results; 2: no Vulkan to test
 * The shader, in SPIR-V assembly (spirv-as --target-env vulkan1.2): what metal2vulkan emits for saturate(fabs(x)) in
 * half, FAbs then NClamp(0, 1) on 16-bit floats, with SignedZeroInfNanPreserve 16; x comes in and goes out as float.
 *     OpCapability Shader; OpCapability Float16; OpCapability SignedZeroInfNanPreserve
 *     OpEntryPoint GLCompute %main "main" %idx %buf; OpExecutionMode %main LocalSize 8 1 1
 *     OpExecutionMode %main SignedZeroInfNanPreserve 16
 *     buf: StorageBuffer, set 0 binding 0, { float[] }; idx: LocalInvocationIndex
 *     %x = buf[idx]; %xh = OpFConvert half %x; %a = FAbs %xh; %c = NClamp %a 0.0h 1.0h; buf[idx] = OpFConvert float %c
 */
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <dlfcn.h>
#include <math.h>
#include <stdio.h>
#include <string.h>

static const uint32_t spirv[] = {
	0x07230203, 0x00010500, 0x00070000, 0x0000001a, 0x00000000, 0x00020011, 0x00000001, 0x00020011,
	0x00000009, 0x00020011, 0x00001172, 0x0006000b, 0x00000001, 0x4c534c47, 0x6474732e, 0x3035342e,
	0x00000000, 0x0003000e, 0x00000000, 0x00000001, 0x0007000f, 0x00000005, 0x00000002, 0x6e69616d,
	0x00000000, 0x00000003, 0x00000004, 0x00060010, 0x00000002, 0x00000011, 0x00000008, 0x00000001,
	0x00000001, 0x00040010, 0x00000002, 0x0000116d, 0x00000010, 0x00040047, 0x00000003, 0x0000000b,
	0x0000001d, 0x00040047, 0x00000005, 0x00000006, 0x00000004, 0x00050048, 0x00000006, 0x00000000,
	0x00000023, 0x00000000, 0x00030047, 0x00000006, 0x00000002, 0x00040047, 0x00000004, 0x00000022,
	0x00000000, 0x00040047, 0x00000004, 0x00000021, 0x00000000, 0x00020013, 0x00000007, 0x00030021,
	0x00000008, 0x00000007, 0x00040015, 0x00000009, 0x00000020, 0x00000000, 0x00030016, 0x0000000a,
	0x00000020, 0x00030016, 0x0000000b, 0x00000010, 0x0003001d, 0x00000005, 0x0000000a, 0x0003001e,
	0x00000006, 0x00000005, 0x00040020, 0x0000000c, 0x0000000c, 0x00000006, 0x00040020, 0x0000000d,
	0x0000000c, 0x0000000a, 0x00040020, 0x0000000e, 0x00000001, 0x00000009, 0x0004003b, 0x0000000c,
	0x00000004, 0x0000000c, 0x0004003b, 0x0000000e, 0x00000003, 0x00000001, 0x0004002b, 0x00000009,
	0x0000000f, 0x00000000, 0x0004002b, 0x0000000b, 0x00000010, 0x00000000, 0x0004002b, 0x0000000b,
	0x00000011, 0x00003c00, 0x00050036, 0x00000007, 0x00000002, 0x00000000, 0x00000008, 0x000200f8,
	0x00000012, 0x0004003d, 0x00000009, 0x00000013, 0x00000003, 0x00060041, 0x0000000d, 0x00000014,
	0x00000004, 0x0000000f, 0x00000013, 0x0004003d, 0x0000000a, 0x00000015, 0x00000014, 0x00040073,
	0x0000000b, 0x00000016, 0x00000015, 0x0006000c, 0x0000000b, 0x00000017, 0x00000001, 0x00000004,
	0x00000016, 0x0008000c, 0x0000000b, 0x00000018, 0x00000001, 0x00000051, 0x00000017, 0x00000010,
	0x00000011, 0x00040073, 0x0000000a, 0x00000019, 0x00000018, 0x0003003e, 0x00000014, 0x00000019,
	0x000100fd, 0x00010038,
};

#define N 8
static const float in[N] = {-2, -1, -0.5f, -0.25f, 0.25f, 0.5f, 1, 2};

static int fail(const char *what, VkResult r)
{
	fprintf(stderr, "lavapipe check: %s: VkResult %d\n", what, r);
	return 2;
}
#define CK(call) do { VkResult r_ = (call); if (r_ != VK_SUCCESS) return fail(#call, r_); } while (0)
#define F(name) PFN_##name name = (PFN_##name)gipa(inst, #name)

int main(void)
{
	void *lib = dlopen("libvulkan.so.1", RTLD_NOW);
	if (!lib) {
		fprintf(stderr, "lavapipe check: no Vulkan loader: %s\n", dlerror());
		return 2;
	}
	PFN_vkGetInstanceProcAddr gipa = (PFN_vkGetInstanceProcAddr)dlsym(lib, "vkGetInstanceProcAddr");
	VkInstance inst = VK_NULL_HANDLE;
	F(vkCreateInstance);
	VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_2};
	CK(vkCreateInstance(&(VkInstanceCreateInfo){.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app}, NULL, &inst));
	F(vkEnumeratePhysicalDevices); F(vkGetPhysicalDeviceProperties2); F(vkGetPhysicalDeviceMemoryProperties);
	F(vkCreateDevice); F(vkGetDeviceQueue); F(vkCreateBuffer); F(vkGetBufferMemoryRequirements); F(vkAllocateMemory);
	F(vkBindBufferMemory); F(vkMapMemory); F(vkCreateDescriptorSetLayout); F(vkCreatePipelineLayout);
	F(vkCreateShaderModule); F(vkCreateComputePipelines); F(vkCreateDescriptorPool); F(vkAllocateDescriptorSets);
	F(vkUpdateDescriptorSets); F(vkCreateCommandPool); F(vkAllocateCommandBuffers); F(vkBeginCommandBuffer);
	F(vkCmdBindPipeline); F(vkCmdBindDescriptorSets); F(vkCmdDispatch); F(vkEndCommandBuffer); F(vkQueueSubmit);
	F(vkQueueWaitIdle);
	uint32_t n = 1;
	VkPhysicalDevice pd;
	VkResult er = vkEnumeratePhysicalDevices(inst, &n, &pd);
	if ((er != VK_SUCCESS && er != VK_INCOMPLETE) || n == 0)
		return fail("no Vulkan device", er);
	VkPhysicalDeviceFloatControlsProperties fc = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FLOAT_CONTROLS_PROPERTIES};
	VkPhysicalDeviceProperties2 pp = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &fc};
	vkGetPhysicalDeviceProperties2(pd, &pp);
	if (!fc.shaderSignedZeroInfNanPreserveFloat16) {
		fprintf(stderr, "lavapipe check: %s lacks shaderSignedZeroInfNanPreserveFloat16\n", pp.properties.deviceName);
		return 2;
	}
	VkPhysicalDeviceVulkan12Features f12 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, .shaderFloat16 = VK_TRUE};
	float prio = 1;
	VkDeviceQueueCreateInfo qci = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueCount = 1, .pQueuePriorities = &prio};
	VkDevice dev;
	CK(vkCreateDevice(pd, &(VkDeviceCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &f12,
		.queueCreateInfoCount = 1, .pQueueCreateInfos = &qci}, NULL, &dev));
	VkQueue q;
	vkGetDeviceQueue(dev, 0, 0, &q);

	VkBuffer buf;
	CK(vkCreateBuffer(dev, &(VkBufferCreateInfo){.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = sizeof in,
		.usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT}, NULL, &buf));
	VkMemoryRequirements mr;
	vkGetBufferMemoryRequirements(dev, buf, &mr);
	VkPhysicalDeviceMemoryProperties mp;
	vkGetPhysicalDeviceMemoryProperties(pd, &mp);
	const VkMemoryPropertyFlags want = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
	uint32_t t = 0;
	while (t < mp.memoryTypeCount && !((mr.memoryTypeBits >> t & 1) && (mp.memoryTypes[t].propertyFlags & want) == want))
		t++;
	VkDeviceMemory mem;
	CK(vkAllocateMemory(dev, &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
		.allocationSize = mr.size, .memoryTypeIndex = t}, NULL, &mem));
	CK(vkBindBufferMemory(dev, buf, mem, 0));
	float *v;
	CK(vkMapMemory(dev, mem, 0, sizeof in, 0, (void **)&v));
	memcpy(v, in, sizeof in);

	VkDescriptorSetLayoutBinding b = {.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1,
		.stageFlags = VK_SHADER_STAGE_COMPUTE_BIT};
	VkDescriptorSetLayout dsl;
	CK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
		.bindingCount = 1, .pBindings = &b}, NULL, &dsl));
	VkPipelineLayout pl;
	CK(vkCreatePipelineLayout(dev, &(VkPipelineLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
		.setLayoutCount = 1, .pSetLayouts = &dsl}, NULL, &pl));
	VkShaderModule sm;
	CK(vkCreateShaderModule(dev, &(VkShaderModuleCreateInfo){.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
		.codeSize = sizeof spirv, .pCode = spirv}, NULL, &sm));
	VkPipeline pipe;
	CK(vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &(VkComputePipelineCreateInfo){.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
		.stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_COMPUTE_BIT,
		.module = sm, .pName = "main"}, .layout = pl}, NULL, &pipe));
	VkDescriptorPool dp;
	CK(vkCreateDescriptorPool(dev, &(VkDescriptorPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, .maxSets = 1,
		.poolSizeCount = 1, .pPoolSizes = &(VkDescriptorPoolSize){VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1}}, NULL, &dp));
	VkDescriptorSet ds;
	CK(vkAllocateDescriptorSets(dev, &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
		.descriptorPool = dp, .descriptorSetCount = 1, .pSetLayouts = &dsl}, &ds));
	vkUpdateDescriptorSets(dev, 1, &(VkWriteDescriptorSet){.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = ds,
		.descriptorCount = 1, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
		.pBufferInfo = &(VkDescriptorBufferInfo){buf, 0, VK_WHOLE_SIZE}}, 0, NULL);

	VkCommandPool cp;
	CK(vkCreateCommandPool(dev, &(VkCommandPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO}, NULL, &cp));
	VkCommandBuffer cb;
	CK(vkAllocateCommandBuffers(dev, &(VkCommandBufferAllocateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
		.commandPool = cp, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1}, &cb));
	CK(vkBeginCommandBuffer(cb, &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
	vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
	vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pl, 0, 1, &ds, 0, NULL);
	vkCmdDispatch(cb, 1, 1, 1);
	CK(vkEndCommandBuffer(cb));
	CK(vkQueueSubmit(q, 1, &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cb}, VK_NULL_HANDLE));
	CK(vkQueueWaitIdle(q));

	int bad = 0;
	for (int i = 0; i < N; i++) {
		float e = fminf(fabsf(in[i]), 1);
		if (v[i] != e) {
			fprintf(stderr, "lavapipe check: %s: clamp(abs(%g), 0, 1) in half gave %g, not %g (x86sim#905: an LLVM before 21.1?)\n",
				pp.properties.deviceName, in[i], v[i], e);
			bad = 1;
		}
	}
	if (!bad)
		printf("lavapipe check: %s: clamp(abs(x), 0, 1) in half is right\n", pp.properties.deviceName);
	return bad;
}
